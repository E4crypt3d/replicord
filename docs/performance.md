# Performance

Measured, not estimated. Numbers below are from a microbenchmark that exercises
the capture, export, and apply paths. They are a baseline for tracking changes,
not a promise for a particular application.

## Method

- Hardware: Oracle Cloud A1 free instance, 2x Arm Neoverse-N1, Linux aarch64
  (`uname -r` 7.0.0-1017-oracle).
- Command: `cargo run --release -p replicord --example perf`, release profile,
  20,000 rows, in-memory SQLite from the bundled engine, one writer per
  replica.
- Workload: single-column inserts into a table with an `INTEGER PRIMARY KEY`;
  the baseline uses the same insert statement with no replication triggers.
  Export reads all operations through the public API; apply sends them to a
  second in-memory replica in batches of 512.
- Timings are wall clock on a shared free-tier VM and vary noticeably between
  runs (the same build ranged from 16.9k to 18.9k captured inserts/s). The
  figures below are medians of three runs, interleaved with a build from the
  preceding commit to control for machine noise. Re-run before drawing
  conclusions; do not compare across machines.

## Baseline result (2026-12-07)

| Path | Rows/ops | Median time | Median rate |
|---|---|---|---|
| Raw SQLite insert | 20,000 | 0.055 s | ~360,000 rows/s |
| Captured insert (triggers + log) | 20,000 | 1.133 s | 17,649 rows/s |
| Incremental export | 20,000 ops | 0.037 s | ~540,000 ops/s |
| Idempotent apply | 20,000 ops | 1.107 s | 18,047 ops/s |

The same build was also measured against the preceding commit (18.3k/18.8k one
run, 16.8k/17.5k the next): the choices below did not regress throughput, the
machine did.

Capture is dominated by SQLite write amplification: each row adds one operation
row, one dependency row, and one clock-row update inside the application
transaction. Apply is dominated by the operation-log write and the clock
update; the data-table statement and the before-value check were folded into a
single conditional `UPDATE`.

## Deliberate choices that affect these numbers

- The applied clock is written once per transaction with its final value, not
  once per operation.
- Lamport time is derived from the applied clock instead of being stored, which
  removes one row write per captured operation.
- Dependency vectors are stored row-wise. They are the price of exact missing
  dependency detection across more than two peers; a single-origin replica
  stores one dependency row per operation.
- Apply uses prepared-statement caching and validates everything before the
  transaction starts.

## Not measured yet

- Network throughput and latency (no transport in this phase).
- Multi-threaded writers on one connection (unsupported by design).
- File-backed databases with `synchronous = FULL`; the in-memory figures above
  exclude fsync cost. Expect the durable path to be bounded by the storage
  device, especially for rotating media.
- Capture overhead on wide rows, blobs, and large multi-column updates.
