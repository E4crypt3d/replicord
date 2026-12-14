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

2026-12-08 record: Oracle Cloud A1, 2× Arm Neoverse-N1, 11 GiB RAM, Ubuntu 26.04,
kernel 7.0.0-1017-oracle, rustc 1.99.1, bundled SQLite 3.54.1. This is a shared
free-tier VM; the spread between identical runs is material. The 2026-12-14
numbers were measured on a local x86_64 machine instead; see
`BENCHMARK_RESULTS.md` for that environment. Numbers are not comparable
across machines.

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
3. **Apply statement count.** Business-write prepares dominated apply cost.
   Apply-path business writes now use `prepare_cached`; in the 2026-12-14
   interleaved local runs that raised report-only apply from a 24,372 ops/s
   baseline median to 92,165 ops/s (3.78x, S1) and LWW apply from 16,395 to
   33,673 ops/s (2.05x, S1). The always-created winner index (S2, implemented
   and verified 2026-12-14) then reduced report-only insert apply to
   78,542 ops/s in the S1-vs-S2 round — the accepted tradeoff recorded in
   `BENCHMARK_RESULTS.md` — while making update/delete winner lookup an index
   search on report-only paths as well as LWW paths. The borrowed deps insert
   (V1, implemented and verified 2026-12-14) then raised report-only apply
   from a 75,838 ops/s `a6fc495` median to 81,448 ops/s in the interleaved
   round (+7.40%), and apply with ~20 dependencies from 28,429 to 36,659
   ops/s (+28.95%) in a dedicated harness. The remaining apply costs are the
   operation-log insert itself, dependency inserts, log encoding in
   `encode_row`, the winner lookup, and `read_row` work.
4. **Exact-size framing.** `fit_frame` uses an estimate and then encodes; a
   batch near the frame limit may be trimmed by one operation. Correctness is
   unaffected.
5. **Pending drain.** Now relevance-gated (2026-12-14): a per-instance
   fixpoint claim (clock, blocker origins, pending count, SQLite
   `data_version`) skips the drain when no blocker origin has advanced, and
   a drain that runs loads the pending set once and resolves it in memory.
   Large parked queues no longer tax unrelated batches (see
   `BENCHMARK_RESULTS.md`).

## Optimization candidates, in order

| Candidate | Expected effect | Risk | Gate |
|---|---|---|---|
| Statement caching for apply-path business writes (`prepare_cached`) | measured 2026-12-14: apply 24,372 to 92,165 ops/s (3.78x), LWW 16,395 to 33,673 ops/s (2.05x), interleaved medians | +2 allocations/op and +216 B/op on apply (rusqlite cache key) | Done — measured in `BENCHMARK_RESULTS.md` (2026-12-14 section) |
| Encode dependency vectors as one blob per operation | removes O(origins) dep rows | metadata/wire format change | design review, migration, old/new fixture |
| Batch operation-log inserts (barrier batching) | remaining log cost is the ops-table insert itself; fewer statements per apply batch | variable columns, deps | not yet implemented (barrier batching candidate) — benchmark + crash tests |
| Snapshot onboarding | shipped in 0.1.0; only the wire transfer remains | to be assessed for the remaining wire transfer | design review before merge |
| Reuse encode buffers for rows/ops | lower allocation rate on wide rows | lifetime complexity | allocation benchmark |
| Exact frame sizing from encoded length | fewer retries at the limit | double encoding cost | benchmark both variants |
| Optional compression at the stream boundary | bandwidth on slow links | CPU, zip-bomb bounds | network benchmark |
| Report-only winner index (always-create) | measured 2026-12-14: report-only update apply at 1,000 rows 189.0 to 32.1 us/op; at 20,000 rows single pilot 3,234.7 us/op to post-fix median 34.0 us/op | insert apply -15.26% and capture -6.25% in the S1-vs-S2 round (LWW -0.43%); accepted tradeoff, despite marginally exceeding the pre-declared <=15% insert-apply gate | Done — implemented and verified 2026-12-14; accepted as-is 2026-12-14 (see `BENCHMARK_RESULTS.md`) |
| Remove `encode_row` clones | implemented and verified 2026-12-14: capture 150,000/722 to 110,000/521 allocations/B-op (-26.7%), apply 190,099/1,386 to 150,099/1,185 (-21%), export unchanged; wall-clock within ±5% all paths (neutral), byte-identical output | none realised; wire output unchanged | Done — implemented and verified 2026-12-14 (see `BENCHMARK_RESULTS.md`) |
| Borrowed dependency-row parameters in `log_op` (deps insert) | implemented and verified 2026-12-14 (V1): report-only apply 75,838 to 81,448 ops/s (+7.40%), LWW 33,001 to 33,502 (+1.52%), apply with ~20 dependencies 28,429 to 36,659 ops/s (+28.95%, dedicated harness, deps median 20); apply allocations 150,158/1,186 to 90,168/691 (-6.0/op, -40% allocations), capture and export unchanged; multi-row insert with borrowed params (no owned `Vec<Value>`/`to_vec` clones), SQL cached per arity (<=64 retained, ~56 KiB bound), byte-identical SQL | none realised; generated SQL unchanged | Done — implemented and verified 2026-12-14 (see `BENCHMARK_RESULTS.md`) |
| IN to BETWEEN checks | not yet measured | metadata v6; bundle with the dependency-blob change | design review, migration, old/new fixture |
| Pending drain gating | implemented and verified 2026-12-14: unrelated 512-op batches with 19,999 parked 30.53 ms pre-fix to 7.55–7.69 ms post-fix (control 6.22–6.38 ms, 1.19–1.24x; gate <=12.7 ms / 2x PASS); parking chunks flat ~1.9/1.4 ms first/last (was 1.9 ms growing to 17–26 ms); unblock 314–322 ms, `applied=20000`, `drained=19999`, `pending=0` | claim staleness bounded: worst case an external commit delays a drain by one batch, never permanently (verified); claim invalidated on rekey, unregister, snapshot import/merge, and open | Done — implemented and verified 2026-12-14: 250 workspace tests (5 `pending_drain`), 268 with all features, `fmt`/`clippy` clean, perf insert paths unchanged vs S3 within ~1–3% (see `BENCHMARK_RESULTS.md`) |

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
