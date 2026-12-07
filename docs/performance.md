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

## Baseline result (latest run)

| Path | Rows/ops | Time | Rate |
|---|---|---|---|
| Raw SQLite insert | 20,000 | 0.048–0.059 s | 338,000–420,000 rows/s |
| Captured insert (triggers + log) | 20,000 | 1.01–1.03 s | 19,400–19,900 rows/s |
| Incremental export | 20,000 ops | 0.039–0.055 s | 360,000–516,000 ops/s |
| Idempotent apply | 20,000 ops | 0.97–1.10 s | 18,200–20,600 ops/s |

The same benchmark before per-table SQL caching and borrowed statement
parameters measured 1.13 s captured and 1.11 s apply. The difference is within
this machine's run-to-run spread; treat the change as neutral-to-modest rather
than a claimed speedup. It does remove one SQL string allocation and one owned
value copy per operation, which matters more for large text and blobs than for
the small rows measured here.

## Where the time goes

The baseline business insert costs about 2.4 µs/row. Capture costs about 50 µs
per row, and apply about the same, so the fixed per-operation cost is the
target, not the row payload.

For one captured insert, the triggers execute inside the application's
transaction:

1. one `_replicord_ops` insert, with subqueries for the peer id, next counter,
   and next Lamport value;
2. one `_replicord_op_deps` insert selecting every origin with applied work;
3. one `_replicord_clock` update;
4. one `replicord_encode_row` UDF call that converts and postcard-encodes every
   replicated column.

Apply adds the data-table write, the `_replicord_ops` insert, one dependency
row per dependency, and one clock update. The clock itself is persisted once per
batch, and pending-operation usage is read once per batch instead of once per
buffered operation. SQL text for every table is built at registration; the hot
path only borrows it.

Dependency storage is the scaling limit: **each local write stores one
dependency row per origin that has applied work**. Measured capture with seeded
origins:

| Known origins | Captured inserts/s |
|---|---|
| 2 (self + one peer) | ~19,200 |
| 6 | ~12,900 |
| 21 | ~12,750 |

The step from 2 to 6 origins is real; beyond that, fixed statement overhead
dominates in this range. A mesh with hundreds of active origins would spend
most of its write budget on dependency rows. Reducing that requires a compact
encoded version vector per operation or a sparse causal summary, which is a
future format change, not a tuning flag. Until then, bound the number of
long-lived origins that write to the same replicated tables.

## Query plans

`cargo run --release -p replicord --example query_plans` prints the plans used
by the hot statements. On SQLite 3.54.1:

- Export by `(origin_id, counter)` uses the covering autoindex on the operation
  table, with no temporary B-tree.
- Presence and per-column winner lookups use `_replicord_ops_winner`
  (`table_name, pk, lamport DESC, origin_id DESC, counter DESC`), so they stop
  at the first matching row instead of sorting.
- Dependency range reads use the `(origin_id, counter)` primary-key index.
- The pending-usage scan runs once per apply batch, not per operation.

The winner index exists only while a table with a resolved (LWW or custom)
policy is registered; ReportOnly-only databases do not pay its write cost.

## Deliberate choices that affect these numbers

- The applied clock is written once per transaction with its final value, not
  once per operation.
- Lamport time is derived from the applied clock instead of being stored, which
  removes one row write per captured operation. The derivation scans the clock
  table, whose size is the number of known origins.
- Dependency vectors are stored row-wise. They are the price of exact missing
  dependency detection across more than two peers.
- Apply validates everything before the transaction starts, caches prepared
  statements, and borrows values instead of copying text and blobs into owned
  `rusqlite::Value`s.
- The pending queue keeps a cached `(count, bytes)` budget for the duration of
  one apply transaction, so a large queue cannot turn into quadratic scans.

## Not measured yet

- Network throughput and latency. Loopback TCP, Unix-socket, WebSocket, and
  mutual-TLS sessions are covered functionally by end-to-end tests, not
  benchmarked.
- Multi-threaded writers sharing one connection. `Replica` is `Send` but not
  `Sync`; use one connection per thread or guard it with a mutex. Concurrent
  writer throughput is a planned benchmark.
- File-backed databases with `synchronous = FULL`; the in-memory figures above
  exclude fsync cost. Expect the durable path to be bounded by the storage
  device, especially for rotating media.
- Capture overhead on wide rows, blobs, and large multi-column updates.
