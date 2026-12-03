//! The benchmarks of spec 03 §13: targets on the dev machine, not guarantees. Run with
//!
//! ```text
//! cargo bench -p silsila-core --features testkit --bench silsila [-- [<percent>] [--machine "<name>"] [--record]]
//! ```
//!
//! `<percent>` scales the fixture (default 100 = the full 100k-node / 500k-edge fixture). The binary prints a
//! Markdown section with the results. A full run in a release build also appends that section to
//! `docs/bench/silsila.md`, the record of every measurement (decision D-03-25); `--record` appends at any size,
//! and `--machine` names the machine in the section's heading (spec 11: benchmarks are recorded with the machine
//! named). The workloads live in `silsila_core::testkit::bench`, where a slow-tier test runs each once at 1 % so
//! this binary keeps working.
#![forbid(unsafe_code)]
// A bench binary reports on stdout.
#![allow(clippy::print_stdout)]

use std::io::Write as _;
use std::time::{Duration, Instant};

use silsila_core::testkit::FixtureSpec;
use silsila_core::testkit::bench::{self, BenchEnv, RunInfo, Timing};
use silsila_core::{PprReference, PprResult, SilsilaError};

/// Where a recorded run goes (D-03-25).
const RECORD: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/bench/silsila.md");

/// Runs `f` `n` times; returns each duration, sorted, and each result in run order.
// D-03-9: benches time with std::time::Instant; no bench framework dependency.
#[allow(clippy::disallowed_methods)]
fn sample<T>(n: usize, mut f: impl FnMut(usize) -> T) -> (Vec<Duration>, Vec<T>) {
    let mut times = Vec::with_capacity(n);
    let mut results = Vec::with_capacity(n);
    for i in 0..n {
        let t = Instant::now();
        let r = std::hint::black_box(f(i));
        times.push(t.elapsed());
        results.push(r);
    }
    times.sort_unstable();
    (times, results)
}

fn timing(name: &'static str, target_p95: Option<Duration>, samples: Vec<Duration>) -> Timing {
    Timing {
        name,
        target_p95,
        samples,
    }
}

/// Resident memory on Linux (`/proc/self/statm`, 4 KiB pages); `None` elsewhere.
fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096)
}

/// The command line: (percent, machine, record).
fn args() -> (usize, Option<String>, bool) {
    let mut percent = 100;
    let mut machine = None;
    let mut record = false;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--machine" => machine = it.next(),
            "--record" => record = true,
            // `cargo bench` passes `--bench` to a harness-free binary.
            "--bench" => {}
            other => match other.parse() {
                Ok(p) if (1..=100).contains(&p) => percent = p,
                _ => println!("ignoring argument {other:?}"),
            },
        }
    }
    let release = !cfg!(debug_assertions);
    (percent, machine, record || (percent == 100 && release))
}

/// Truncated count and top-20 agreement of PPR results with a reference (computed outside the timed loop).
fn ppr_note(
    name: &str,
    results: &[Result<PprResult, SilsilaError>],
    reference: &Result<PprReference, SilsilaError>,
) -> String {
    let truncated = results
        .iter()
        .filter(|r| r.as_ref().is_ok_and(|r| r.truncated))
        .count();
    let agreement = match (results.first(), reference) {
        (Some(Ok(r)), Ok(reference)) => format!(
            "{:.2}",
            bench::top_k_overlap(&r.scores, &reference.scores, 20)
        ),
        _ => "not measured (error)".to_string(),
    };
    format!(
        "`{name}`: truncated {truncated}/{}, top-20 agreement with `ppr_reference` at the same view {agreement}",
        results.len()
    )
}

#[allow(clippy::disallowed_methods)] // D-03-9, as above
fn main() {
    let (percent, machine, record) = args();
    let spec = FixtureSpec::BENCH.scaled(percent);
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().build() else {
        println!("cannot start a tokio runtime");
        return;
    };
    let started = Instant::now();
    let env: BenchEnv = match rt.block_on(bench::setup(&spec)) {
        Ok(env) => env,
        Err(e) => {
            println!("fixture setup failed: {e}");
            return;
        }
    };
    let st = env.space.stats();
    let fixture = format!(
        "{} nodes, {} versions ({} current), head {}, written through `Space::write` in {:?}",
        st.nodes,
        st.versions,
        st.current_versions,
        st.head.0,
        started.elapsed()
    );
    println!("fixture {percent} %: {fixture}");
    let mut notes = vec![match resident_bytes() {
        Some(b) => format!(
            "arena resident memory after load: {} MiB (report only)",
            b >> 20
        ),
        None => {
            "arena resident memory after load: not measured on this platform (report only)".into()
        }
    }];
    let mut timings = Vec::new();

    let (d, current) = sample(200, |_| bench::ppr_push_current(&env));
    timings.push(timing(
        "ppr_push_current",
        Some(Duration::from_millis(20)),
        d,
    ));
    let (d, as_of) = sample(200, |_| bench::ppr_push_as_of(&env));
    timings.push(timing("ppr_push_as_of", None, d));
    let (d, mut reference) = sample(3, |_| bench::ppr_reference(&env));
    timings.push(timing("ppr_reference", None, d));
    let reference = reference.swap_remove(0);
    notes.push(ppr_note("ppr_push_current", &current, &reference));
    let reference_as_of = bench::ppr_reference_as_of(&env);
    notes.push(ppr_note("ppr_push_as_of", &as_of, &reference_as_of));
    let (d, _) = sample(10_000, |i| bench::facts_current_sp(&env, i));
    timings.push(timing(
        "facts_current_sp",
        Some(Duration::from_micros(50)),
        d,
    ));
    let (d, _) = sample(1_000, |i| bench::facts_as_of(&env, i));
    timings.push(timing("facts_as_of", None, d));
    let (d, _) = sample(200, |i| rt.block_on(bench::write_100_asserts(&env, i)));
    timings.push(timing(
        "write_100_asserts",
        Some(Duration::from_millis(5)),
        d,
    ));

    let run = RunInfo {
        machine: machine.unwrap_or_else(|| {
            format!(
                "{} {} (machine not named: pass --machine)",
                std::env::consts::OS,
                std::env::consts::ARCH
            )
        }),
        profile: if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        percent,
        fixture,
        notes,
    };
    let section = bench::report(&run, &timings);
    println!("\n{section}");
    if record {
        let written = std::fs::OpenOptions::new()
            .append(true)
            .open(RECORD)
            .and_then(|mut f| f.write_all(format!("\n{section}").as_bytes()));
        match written {
            Ok(()) => println!("appended to {RECORD}"),
            Err(e) => println!("could not append to {RECORD}: {e}"),
        }
    }
}
