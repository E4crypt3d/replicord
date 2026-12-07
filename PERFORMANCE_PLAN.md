# Performance plan

Status: active. Numbers live in `BENCHMARK_RESULTS.md`; measured allocation
counts live in `MEMORY_AND_ALLOCATION_REPORT.md`.

## Rules

1. Measure before changing a hot path. Record the command, hardware, workload
   and observed spread.
2. Correctness and durability win. A faster apply that weakens the
   business-write/log atomicity is rejected.
3. Optimize allocation rate and statement work before micro-tuning.
4. Every optimization keeps or adds a regression test; a benchmark alone is not
   a test.
5. Do not compare numbers across machines or claim a speedup inside the observed
   run-to-run spread.

## Environment record

Every result file records:

- CPU and core count (`lscpu`), RAM, kernel, distribution.
- `rustc -V`, `cargo -V`, active toolchain.
- SQLite version (`SELECT sqlite_version()`), bundled or system.
- `Cargo.lock` versions of rusqlite, libsqlite3-sys, postcard, serde, rustls.
- Build profile (`--release`), debug assertions, codegen units.
- Exact command and workload parameters.

Current machine: Oracle Cloud A1, 2× Arm Neoverse-N1, 11 GiB RAM, Ubuntu 26.04,
kernel 7.0.0-1017-oracle, rustc 1.99.1, bundled SQLite 3.54.1. This is a shared
free-tier VM; the spread between identical runs is material.

## Benchmark matrix

| ID | Scenario | Status | Harness |
|---|---|---|---|
| P-01 | Raw SQLite insert baseline | measured | `examples/perf.rs` |
| P-02 | Captured insert, report-only | measured | `examples/perf.rs` |
| P-03 | Captured insert, 2/6/21 origins | measured | `examples/perf.rs` |
| P-04 | Incremental export | measured | `examples/perf.rs` |
| P-05 | Apply, report-only | measured | `examples/perf.rs` |
| P-06 | Apply, LWW | measured | `examples/perf.rs` |
| P-07 | Allocation count per path | measured | `examples/alloc_profile.rs` |
| P-08 | Single-operation replication latency | planned | session harness |
| P-09 | Batch replication throughput (1, 64, 512 ops) | planned | session harness |
| P-10 | Long-offline catch-up (100k+ ops) | planned | file replicas |
| P-11 | Three-peer mesh convergence time | planned | file replicas |
| P-12 | Serialization / deserialization only | planned | core bench |
| P-13 | Conflict-heavy apply | planned | forced conflicts |
| P-14 | Database growth per operation | planned | file size sampler |
| P-15 | Recovery time after interruption | planned | fault harness |
| P-16 | Network throughput/latency (TCP, WebSocket, TLS) | planned | loopback benches |
| P-17 | Peak RSS under a large backlog | planned | `/proc` sampler |
| P-18 | Prune duration and space reclaimed | planned | file replica |

## What is measured now

`cargo run --release -p replicord --example perf` reports P-01 through P-06 and
P-03. `cargo run --release -p replicord --example alloc_profile` reports P-07.
Both use in-memory databases, one writer, 20,000 rows (10,000 for allocations).
Neither includes fsync cost.

## Known bottlenecks

1. **Capture write amplification.** Each local write adds an operation row, one
   dependency row per known origin with applied work, a clock update, and a
   Lamport update. This dominates the 40–70× gap over a raw insert.
2. **Dependency row scaling.** A mesh with many active origins writes many
   dependency rows per operation. Measured capture drops from about 17k rows/s
   with two origins to about 12–13k with twenty-one.
3. **Apply statement count.** Report-only apply is about 17–21k ops/s; LWW adds
   a winner-index lookup per operation and drops to about 13k ops/s.
4. **Exact-size framing.** `fit_frame` uses an estimate and then encodes; a
   batch near the frame limit may be trimmed by one operation. Correctness is
   unaffected.
5. **Pending usage scan.** One `count(*)`/`sum(length(op))` scan per apply
   batch, not per operation. Acceptable, but large pending queues still pay it.

## Optimization candidates, in order

| Candidate | Expected effect | Risk | Gate |
|---|---|---|---|
| Encode dependency vectors as one blob per operation | removes O(origins) dep rows | metadata/wire format change | design review, migration, old/new fixture |
| Batch operation-log inserts | fewer statements per apply batch | variable columns, deps | benchmark + crash tests |
| Snapshot-based onboarding | bounded catch-up for new peers | new format, GC safety | DISTRIBUTED_SYSTEMS_DESIGN review |
| Reuse encode buffers for rows/ops | lower allocation rate on wide rows | lifetime complexity | allocation benchmark |
| Exact frame sizing from encoded length | fewer retries at the limit | double encoding cost | benchmark both variants |
| Optional compression at the stream boundary | bandwidth on slow links | CPU, zip-bomb bounds | network benchmark |

Nothing above is approved by intuition alone. Each candidate needs a failing
measurement, a design note, and a regression test before merge.

## Regression discipline

- A performance change includes before/after output from the same machine,
  preferably interleaved builds.
- A result outside the observed spread is confirmed with at least three runs.
- Allocation regressions are checked with `alloc_profile`; ±10% is noise on this
  VM.
- CI runs correctness, not wall-clock benchmarks. Performance claims in release
  notes must name the measured artifact.
