//! The benchmarks of spec 03 §13: targets on the dev machine, not guarantees. Run with
//! `cargo bench -p silsila-core --features testkit --bench silsila [-- <percent>]`; the optional argument scales
//! the fixture (default 100 = the full 100k-node / 500k-edge fixture). The workloads live in
//! `silsila_core::testkit::bench`, where a slow-tier test runs each once at 1 % so this binary keeps working.
#![forbid(unsafe_code)]
// A bench binary reports on stdout.
#![allow(clippy::print_stdout)]

use std::time::{Duration, Instant};

use silsila_core::testkit::FixtureSpec;
use silsila_core::testkit::bench::{self, BenchEnv};

/// Runs `f` `n` times and returns each duration, sorted.
// D-03-9: benches time with std::time::Instant; no bench framework dependency.
#[allow(clippy::disallowed_methods)]
fn sample<T>(n: usize, mut f: impl FnMut(usize) -> T) -> Vec<Duration> {
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let t = Instant::now();
        std::hint::black_box(f(i));
        out.push(t.elapsed());
    }
    out.sort_unstable();
    out
}

fn pct(d: &[Duration], p: usize) -> Duration {
    d[(d.len() * p / 100).min(d.len() - 1)]
}

fn report(name: &str, target: &str, d: &[Duration]) {
    println!(
        "{name:<20} n={:<6} p50={:>12?} p95={:>12?}  target: {target}",
        d.len(),
        pct(d, 50),
        pct(d, 95)
    );
}

/// Resident memory on Linux (`/proc/self/statm`, 4 KiB pages); `None` elsewhere.
fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096)
}

#[allow(clippy::disallowed_methods)] // D-03-9, as above
fn main() {
    let percent: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(100);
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
    println!(
        "fixture {percent} %: {} nodes, {} versions ({} current), head {}, written in {:?}",
        st.nodes,
        st.versions,
        st.current_versions,
        st.head.0,
        started.elapsed()
    );
    match resident_bytes() {
        Some(b) => println!(
            "arena resident memory after load: {} MiB (report only)",
            b >> 20
        ),
        None => println!(
            "arena resident memory after load: not measured on this platform (report only)"
        ),
    }
    let reference = bench::ppr_reference(&env);
    let mut truncated = 0usize;
    let mut agreement = 0.0;
    let d = sample(200, |_| {
        let r = bench::ppr_push_current(&env);
        if let (Ok(r), Ok(reference)) = (&r, &reference) {
            truncated += usize::from(r.truncated);
            agreement = bench::top_k_overlap(&r.scores, &reference.scores, 20);
        }
        r
    });
    report("ppr_push_current", "warm p95 <= 20 ms", &d);
    println!(
        "  truncated rate {}/200, top-20 agreement with ppr_reference {agreement:.2}",
        truncated
    );
    let d = sample(200, |_| bench::ppr_push_as_of(&env));
    report("ppr_push_as_of", "report only", &d);
    let d = sample(3, |_| bench::ppr_reference(&env));
    report("ppr_reference", "report only", &d);
    let d = sample(10_000, |i| bench::facts_current_sp(&env, i));
    report("facts_current_sp", "warm p95 <= 50 us", &d);
    let d = sample(1_000, |i| bench::facts_as_of(&env, i));
    report("facts_as_of", "report only", &d);
    let d = sample(200, |i| rt.block_on(bench::write_100_asserts(&env, i)));
    report("write_100_asserts", "p95 <= 5 ms", &d);
}
