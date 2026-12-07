# Performance report

Status: 2026-12-08. Detailed numbers, environment, and commands are in
`BENCHMARK_RESULTS.md`. The improvement plan is in `PERFORMANCE_PLAN.md`.

## Current picture

| Path | Observed (quiet runs) | Notes |
|---|---|---|
| Raw SQLite insert | 303k–405k rows/s | Baseline, in-memory |
| Captured insert | 15.8k–16.6k rows/s | Triggers, log, deps, clock, Lamport |
| Incremental export | 606k–643k ops/s | Covering index on `(origin, counter)` |
| Apply, report-only | 15.9k–18.7k ops/s | Data + log + deps + clock |
| Apply, LWW | 11.4k–11.5k ops/s | Adds a winner-index lookup |
| Allocations, capture | 15.0/op, 722 B/op | Process-wide, includes SQLite |
| Allocations, export | 9.2/op, 2,127 B/op | |
| Allocations, apply | 17.0/op, 1,170 B/op | |

Do not compare these to another machine. One run during concurrent nightly/Miri
installation was 3–4× slower and is retained in the benchmark file as an example
of the environment's variance.

## What dominates

1. **SQLite statement work per captured row.** Five effects per write: business
   row, operation row, dependency rows, clock update, Lamport update, plus the
   row encoder. This is the main reason capture is far slower than a raw insert.
2. **Dependency rows scale with known origins.** About 17k rows/s with two
   origins, 11–13k with twenty-one.
3. **LWW lookups.** Each applied LWW operation reads the winner index. For pure
   inserts this is roughly 40–50% of apply time.
4. **Pending usage scan** once per apply batch, not per operation.

## What is already efficient

- Export reads only the missing prefix through a covering index; no table scan.
- Winner lookups stop at the first index entry (`_replicord_ops_winner`).
- Per-table SQL is built once; prepared statements are cached (128).
- Query parameters borrow text and blobs; no owned `Value` clone per operation.
- Export and pending buffers are byte-bounded before materialization.
- The applied clock is persisted once per batch, not per operation.

## Highest-value next work

| Work | Why | Gate |
|---|---|---|
| Snapshot/bootstrap | Long-offline catch-up and new peers currently need the full log | Format design, migration, compatibility |
| Compact dependency vector per op | Removes O(origins) rows and inserts | Metadata and wire format change |
| Batch log inserts | Fewer statements per apply batch | Crash and constraint tests |
| Allocation profiling with DHAT | Current counts are process-wide, no attribution | Tool availability |
| File-backed benchmarks | The current numbers exclude fsync | Reproducible disk test |
| Network benchmarks | No throughput/latency evidence yet | Loopback bench harness |

No optimization is accepted without a before/after measurement and a regression
test.
