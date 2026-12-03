# silsila benchmarks

This file records every measured run of the `silsila-core` benchmarks of
[spec 03 §13](../../specs/03-SILSILA-BITEMPORAL-GRAPH.md#13-benchmarks-targets-not-guarantees) (decision D-03-25).
The targets are benchmark targets on the dev machine, to be confirmed or revised after the first measurement. They
are never guarantees, and no test gates on them (spec 11 G6).

## How to run

On a quiet machine (no other build or test running), from the repository root:

```sh
cargo bench -p silsila-core --features testkit --bench silsila -- --machine "dev machine: Intel Mac, macOS 26.7.3"
```

The bench writes the fixture of spec 03 §13 (100,000 nodes, 500,000 node edges, 200,000 literal facts) through
`Space::write` into a `MemGraphStore`, times each workload in a release build, prints a Markdown section and appends
it to this file under "Runs". Commit the new section. `-- 10` runs 10 % of the fixture and only prints; add
`--record` to append such a run anyway. Without `--machine` the heading names only the operating system and the CPU
architecture; name the machine before you commit.

## Targets

| benchmark | target | measured by |
|---|---|---|
| `ppr_push_current`: 20 seeds, `Current` / `At(now)`, α 0.5, ε 1e-4, cap 10,000 | warm p95 ≤ 20 ms; p50 reported | this bench |
| `ppr_push_as_of`: the same at `AsOfRev(head / 2)` | report only | this bench |
| `ppr_reference`: power iteration on the fixture | report only | this bench |
| `facts_current_sp`: one (subject, predicate) at `Current` | warm p95 ≤ 50 µs | this bench |
| `facts_as_of`: one subject, `AsOfRev(head / 2)`, `ValidView::All` | report only | this bench |
| `write_100_asserts`: plan + apply, `MemGraphStore` | p95 ≤ 5 ms | this bench |
| `load_redb`: `load_namespace` + arena build of the fixture | ≤ 10 s | `silsila-redb` (M3b) |
| `load_pg`: the same from PostgreSQL | ≤ 20 s | `silsila-pg`, integration machine (M3b) |
| arena resident memory after load | report only | this bench (Linux only; elsewhere it prints "not measured") |

Both `ppr_push_*` benches also report their `truncated` rate and their top-20 agreement with `ppr_reference` at the
same view.

## Runs

Each recorded run appends a section below, newest last.
