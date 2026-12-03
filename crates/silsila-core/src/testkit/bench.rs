//! The benchmark workloads of spec 03 §13, shared by the timed bench binary (`benches/silsila.rs`) and the
//! slow-tier smoke test, which runs each once at 1 % of the fixture size so the bench code keeps compiling and
//! stays correct. Timing lives only in the bench binary (decision D-03-9); [`report`] formats its results as the
//! Markdown section that a full run appends to `docs/bench/silsila.md` (decision D-03-25).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use super::clock::{SeqIdGen, SimulatedClock};
use super::fixture::{
    FIXTURE_SPAN_MS, FIXTURE_T0, Fixture, FixtureSpec, SplitMix64, node_key, node_kind,
    predicate_name, synthetic,
};
use crate::config::SilsilaConfig;
use crate::error::SilsilaError;
use crate::graph::{Graph, Space};
use crate::model::{EpochMs, Literal, NamespaceName, NodeId, Provenance, Rev};
use crate::ops::{FactObjectRef, NewValue, NodeRef, Op, WriteBatch, WriteResult};
use crate::ppr::{PprReference, PprRequest, PprResult};
use crate::query::{FactPage, FactQuery, NodeLookup};
use crate::store::MemGraphStore;
use crate::view::{TemporalView, TxView, ValidView};

/// A loaded fixture: the graph over a `MemGraphStore`, its space, the node ids by fixture index and 20 seeds.
#[derive(Debug)]
pub struct BenchEnv {
    /// The engine.
    pub graph: Graph,
    /// The fixture namespace.
    pub space: Arc<Space>,
    /// The clock (benches advance it before each write).
    pub clock: Arc<SimulatedClock>,
    /// Fixture node `i` → its id.
    pub nodes: Vec<NodeId>,
    /// The 20 PPR seeds.
    pub seeds: Vec<NodeId>,
    /// "Now" on the valid axis: the middle of the fixture's five years.
    pub now: EpochMs,
    /// The fixture that was written.
    pub fixture: Fixture,
}

/// Writes the fixture of `spec` through `Space::write` into a fresh `MemGraphStore`.
///
/// # Errors
///
/// Any write error (none for a fixture from [`synthetic`]).
pub async fn setup(spec: &FixtureSpec) -> Result<BenchEnv, SilsilaError> {
    let fixture = synthetic(spec);
    let clock = Arc::new(SimulatedClock::new(FIXTURE_T0));
    let graph = Graph::new(
        Arc::new(MemGraphStore::new()),
        clock.clone(),
        Arc::new(SeqIdGen::new()),
        SilsilaConfig::default(),
    );
    let name = NamespaceName::new("bench").unwrap_or_else(|_| unreachable!("valid name"));
    let ns = graph.create_namespace(&name, BTreeMap::new()).await?;
    let space = graph.space(ns).await?;
    for b in &fixture.batches {
        clock.advance_ms(1_000);
        space.write(b.clone()).await?;
    }
    let mut nodes = Vec::with_capacity(spec.nodes);
    for i in 0..spec.nodes.max(1) {
        let lookup = NodeLookup::Key {
            kind: node_kind(),
            key: node_key(i),
        };
        if let Some(n) = space.node(&lookup, TxView::Current)? {
            nodes.push(n.id);
        }
    }
    let mut rng = SplitMix64::new(spec.seed ^ 0x5eed);
    let seeds = (0..20).map(|_| nodes[rng.index(nodes.len())]).collect();
    Ok(BenchEnv {
        graph,
        space,
        clock,
        nodes,
        seeds,
        now: EpochMs(FIXTURE_T0 + FIXTURE_SPAN_MS / 2),
        fixture,
    })
}

impl BenchEnv {
    /// The PPR request of the `ppr_push_*` benches: 20 seeds, α 0.5, ε 1e-4, work cap 10,000.
    #[must_use]
    pub fn ppr_request(&self, tx: TxView) -> PprRequest {
        PprRequest::new(
            self.seeds.iter().map(|s| (*s, 1.0)).collect(),
            TemporalView {
                tx,
                valid: ValidView::At(self.now),
            },
        )
    }

    /// Half the head revision (the `*_as_of` benches).
    #[must_use]
    pub fn half_head(&self) -> Rev {
        Rev(self.space.head().0 / 2)
    }
}

/// `ppr_push_current`: forward push at `Current` / `At(now)`.
///
/// # Errors
///
/// None for a loaded fixture.
pub fn ppr_push_current(env: &BenchEnv) -> Result<PprResult, SilsilaError> {
    env.space.ppr(&env.ppr_request(TxView::Current))
}

/// `ppr_push_as_of`: forward push at `AsOfRev(head / 2)`.
///
/// # Errors
///
/// None for a loaded fixture.
pub fn ppr_push_as_of(env: &BenchEnv) -> Result<PprResult, SilsilaError> {
    env.space
        .ppr(&env.ppr_request(TxView::AsOfRev(env.half_head())))
}

/// `ppr_reference`: power iteration at `Current` (tol 1e-12, at most 100,000 iterations).
///
/// # Errors
///
/// None for a loaded fixture.
pub fn ppr_reference(env: &BenchEnv) -> Result<PprReference, SilsilaError> {
    env.space
        .ppr_reference(&env.ppr_request(TxView::Current), 1e-12, 100_000)
}

/// The power-iteration reference at the view of `ppr_push_as_of` (`AsOfRev(head / 2)`), for its top-20 agreement.
///
/// # Errors
///
/// None for a loaded fixture.
pub fn ppr_reference_as_of(env: &BenchEnv) -> Result<PprReference, SilsilaError> {
    env.space.ppr_reference(
        &env.ppr_request(TxView::AsOfRev(env.half_head())),
        1e-12,
        100_000,
    )
}

/// `facts_current_sp`: one (subject, predicate) at `Current`; `i` picks the subject.
///
/// # Errors
///
/// None for a loaded fixture.
pub fn facts_current_sp(env: &BenchEnv, i: usize) -> Result<FactPage, SilsilaError> {
    env.space.facts(&FactQuery {
        subject: Some(env.nodes[i % env.nodes.len()]),
        predicate: Some(predicate_name(0)),
        object: None,
        view: TemporalView {
            tx: TxView::Current,
            valid: ValidView::All,
        },
        limit: 1_000,
    })
}

/// `facts_as_of`: one subject at `AsOfRev(head / 2)`, `ValidView::All`; `i` picks the subject.
///
/// # Errors
///
/// None for a loaded fixture.
pub fn facts_as_of(env: &BenchEnv, i: usize) -> Result<FactPage, SilsilaError> {
    env.space.facts(&FactQuery {
        subject: Some(env.nodes[i % env.nodes.len()]),
        predicate: None,
        object: None,
        view: TemporalView::as_of_rev(env.half_head(), ValidView::All),
        limit: 10_000,
    })
}

/// `write_100_asserts`: one batch of 100 asserts (plan + apply + `MemGraphStore` append); `round` varies the
/// subjects and values.
///
/// # Errors
///
/// None for a loaded fixture.
pub async fn write_100_asserts(env: &BenchEnv, round: usize) -> Result<WriteResult, SilsilaError> {
    let n = env.nodes.len();
    let ops = (0..100)
        .map(|k| {
            let s = (round * 100 + k) % n;
            Op::Assert {
                subject: NodeRef::Id(env.nodes[s]),
                predicate: predicate_name(1),
                value: NewValue::new(
                    FactObjectRef::Literal(Literal::Int(i64::try_from(round).unwrap_or(0))),
                    Provenance::new("bench"),
                ),
                valid: crate::Interval::since(EpochMs(FIXTURE_T0)),
            }
        })
        .collect();
    env.clock.advance_ms(1);
    env.space.write(WriteBatch::new("bench", ops)).await
}

/// Share of the top `k` node ids of `a` that are also in the top `k` of `b` (`1.0` when both are empty).
#[must_use]
pub fn top_k_overlap(a: &[(NodeId, f64)], b: &[(NodeId, f64)], k: usize) -> f64 {
    let top = |v: &[(NodeId, f64)]| -> Vec<NodeId> { v.iter().take(k).map(|x| x.0).collect() };
    let (ta, tb) = (top(a), top(b));
    let n = ta.len().max(tb.len());
    if n == 0 {
        return 1.0;
    }
    ta.iter().filter(|x| tb.contains(x)).count() as f64 / n as f64
}

/// The timings of one benchmark: its sorted samples and its p95 target, if spec 03 §13 sets one.
#[derive(Debug, Clone, PartialEq)]
pub struct Timing {
    /// The benchmark name of spec 03 §13.
    pub name: &'static str,
    /// The p95 target, or `None` for "report only".
    pub target_p95: Option<Duration>,
    /// One duration per run, sorted ascending (at least one).
    pub samples: Vec<Duration>,
}

impl Timing {
    /// The `p`-th percentile by nearest rank (the sample at rank `ceil(p / 100 * n)`, at least the first; `p` in
    /// 0..=100); zero when there are no samples.
    #[must_use]
    pub fn percentile(&self, p: usize) -> Duration {
        match self.samples.len() {
            0 => Duration::ZERO,
            n => self.samples[(n * p).div_ceil(100).clamp(1, n) - 1],
        }
    }
}

/// What a bench run measured, besides the timings.
#[derive(Debug, Clone, PartialEq)]
pub struct RunInfo {
    /// The machine, as the person running the bench named it (spec 11: benchmarks are recorded with the machine
    /// named).
    pub machine: String,
    /// `release` or `debug`.
    pub profile: &'static str,
    /// Fixture size in percent of [`FixtureSpec::BENCH`](super::FixtureSpec::BENCH).
    pub percent: usize,
    /// One line describing the loaded fixture (nodes, versions, head, write time).
    pub fixture: String,
    /// Further report-only lines (resident memory, truncated rates, top-20 agreement).
    pub notes: Vec<String>,
}

/// The Markdown section of one bench run: a heading naming the machine, the run facts, and one table row per
/// benchmark with p50, p95, the p95 target of spec 03 §13 and whether this run met it.
#[must_use]
pub fn report(run: &RunInfo, timings: &[Timing]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "### Run on {}\n", run.machine);
    let _ = writeln!(
        out,
        "- build: {}; fixture: {} % of `FixtureSpec::BENCH`, {}",
        run.profile, run.percent, run.fixture
    );
    for note in &run.notes {
        let _ = writeln!(out, "- {note}");
    }
    out.push_str(
        "\n| benchmark | samples | p50 | p95 | target p95 | met |\n|---|---|---|---|---|---|\n",
    );
    for t in timings {
        let (target, met) = match t.target_p95 {
            None => ("report only".to_string(), "-"),
            Some(d) => (
                format!("≤ {d:?}"),
                if t.percentile(95) <= d { "yes" } else { "no" },
            ),
        };
        let _ = writeln!(
            out,
            "| `{}` | {} | {:?} | {:?} | {target} | {met} |",
            t.name,
            t.samples.len(),
            t.percentile(50),
            t.percentile(95),
        );
    }
    out
}
