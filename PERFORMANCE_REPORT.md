# Performance report

Status: 2026-12-14. Detailed numbers, environment, and commands are in
`BENCHMARK_RESULTS.md`. The improvement plan is in `PERFORMANCE_PLAN.md`.

## Current picture

Local x86_64 machine (i5-1235U), 2026-12-14. Throughput medians below are
from the latest interleaved round (V1 vs `a6fc495`, three rounds per side,
implemented and verified 2026-12-14); allocation rows are S3/V1
(2026-12-14). The machine was not quiet (load average 1.2–2.6,
powersave governor), so treat these as local medians, not quiet-machine
figures. They are not comparable with the 2026-12-08 Arm numbers in
`BENCHMARK_RESULTS.md`.

| Path | Observed | Notes |
|---|---|---|
| Captured insert | 20,691 rows/s | `a6fc495` median in this round 20,706 rows/s (-0.07%); harness includes per-row `execute` |
| Incremental export | 562,281 ops/s | `a6fc495` median in this round 525,103 ops/s (+7.08%, session variance); covering index on `(origin, counter)` |
| Apply, report-only | 81,448 ops/s | Latest interleaved median ('V1 vs `a6fc495`' round): `a6fc495` median in this round 75,838 ops/s (+7.40%), up from 78,542 ops/s in the earlier S1-vs-S2 round; still over 3x the baseline median of 24,372 ops/s |
| Apply, LWW | 33,502 ops/s | `a6fc495` median in this round 33,001 ops/s (+1.52%); adds a winner-index lookup |
| Allocations, capture | 11.0/op, 521 B/op | S3 (2026-12-14): was 15.0/op, 722 B/op before the `encode_row` clone removal; exact every round |
| Allocations, export | 9.2/op, 2,127 B/op | Unchanged, exact every round |
| Allocations, apply | 9.0/op, 691 B/op | V1 (2026-12-14): was 15.0/op, 1,185 B/op before the borrowed deps insert (itself down from 19.0/op, 1,386 B/op at S2); exact every round |

Do not compare these to another machine. Full environment, commands, and
harness caveats are in `BENCHMARK_RESULTS.md`.

## What dominates

1. **SQLite statement work per captured row.** Five effects per write: business
   row, operation row, dependency rows, clock update, Lamport update, plus the
   row encoder. This is the main reason capture is far slower than a raw insert.
2. **Dependency rows scale with known origins.** About 17k rows/s with two
   origins, 11–13k with twenty-one.
3. **Apply statement work.** The business-write prepare cost was the dominant
   apply cost and is now cached via `prepare_cached` (see below); that took
   report-only apply from 24,372 to 92,165 ops/s and LWW apply from 16,395 to
   33,673 ops/s in the S1 interleaved local runs (2026-12-14). The
   always-created report-only winner index (implemented and verified
   2026-12-14) then reduced report-only insert apply to 78,542 ops/s in the
   S1-vs-S2 round. In the latest interleaved round (V1 vs `a6fc495`,
   2026-12-14) report-only apply measured 81,448 ops/s against a 75,838 ops/s
   `a6fc495` median in the same round (+7.40%). The dependency insert no
   longer builds owned parameters per dependency: it uses borrowed
   parameters in a multi-row insert, with the SQL cached per arity. The
   remaining apply work is the operation-log insert itself, dependency
   inserts, and row encoding, plus the winner-index lookup on report-only
   and LWW paths.
4. **Pending drain is relevance-gated** (2026-12-14). A per-instance fixpoint
   claim (clock, blocker origins, pending count, SQLite `data_version`)
   skips the drain — no full decode of the parked backlog — when no blocker
   origin has advanced; when a drain does run, the pending set is loaded
   once and resolved in memory. The older per-batch pending usage scan is
   no longer the pending cost. Unrelated 512-op batches with 19,999 parked
   now measure 7.55–7.69 ms against a 6.22–6.38 ms control, where pre-fix
   they measured 30.53 ms against 6.35 ms (see `BENCHMARK_RESULTS.md`).

## What is already efficient

- Export reads only the missing prefix through a covering index; no table scan.
- Winner lookups stop at the first index entry (`_replicord_ops_winner`).
- The report-only winner index (`_replicord_ops_winner`) is now always created, making update/delete winner lookup an index search (fixes O(log) update/delete apply); measured cost was about 15% on insert apply and about 6% on capture, with LWW unchanged.
- Per-table SQL is built once. Apply-path business writes and internal
  log/pending statements use `prepare_cached`, with the statement-cache
  capacity sized from the registered tables (minimum 128). Capture-side
  application statements remain the caller's responsibility.
- Query parameters borrow text and blobs; no owned `Value` clone per operation.
- `values::encode_row` borrows the row slice and postcard-encodes it directly, with no deep clone of the row (S3, verified 2026-12-14; capture and apply allocations fell, wall-clock essentially neutral). The remaining encode costs are UDF materialisation of the row on capture and encoding the operation log row on apply.
- Export and pending buffers are byte-bounded before materialization.
- Pending drain is relevance-gated and load-once: no full backlog decode on unrelated batches when no blocker origin has advanced, and one in-memory load per actual drain (verified 2026-12-14; see `BENCHMARK_RESULTS.md`).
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
