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
| Raw SQLite insert | 20,000 | 0.048–0.073 s | 274,000–420,000 rows/s |
| Captured insert (triggers + log) | 20,000 | 1.03–1.41 s | 14,100–19,000 rows/s |
| Incremental export | 20,000 ops | 0.031–0.085 s | 235,000–646,000 ops/s |
| Idempotent apply, report-only | 20,000 ops | 0.93–1.22 s | 16,400–21,500 ops/s |
| Idempotent apply, LWW | 20,000 ops | 1.52–1.55 s | 12,900–13,100 ops/s |

Storing and advancing the Lamport counter in `_replicord_state` adds one hot-row
update per captured operation. On this shared VM the effect sits inside the
run-to-run spread in some runs and reaches roughly 15% in others (about 1.19 s
versus 1.03 s). It is the price of the ordering guarantee: without the stored
counter, a local write made immediately after observing a remote write could
tie with the observed operation instead of outranking it. Apply also raises the
counter to the highest applied value, which adds one update per batch, not per
operation.

Per-table SQL caching and borrowed statement parameters remain in place. Their
effect is within this machine's run-to-run spread for small rows, but they
remove one SQL string allocation and one owned value copy per operation, which
matters for large text and blobs.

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
4. one `_replicord_state` Lamport increment;
5. one `replicord_encode_row` UDF call that converts and postcard-encodes every
   replicated column.

Apply adds the data-table write, the `_replicord_ops` insert, one dependency
row per dependency, and one clock update. Under LWW every operation also does a
presence-winner lookup through `_replicord_ops_winner`; for a pure-insert
workload that costs roughly 40–50% of apply time compared with report-only
(1.52 s versus about 1.0 s). Report-only pays nothing for a winner index and a
database without resolved tables does not create one. The clock itself is persisted once per
batch, and pending-operation usage is read once per batch instead of once per
buffered operation. SQL text for every table is built at registration; the hot
path only borrows it.

Dependency storage is the scaling limit: **each local write stores one
dependency row per origin that has applied work**. Measured capture with seeded
origins:

| Known origins | Captured inserts/s |
|---|---|
| 2 (self + one peer) | ~17,000–17,300 |
| 6 | ~14,300–16,100 |
| 21 | ~11,500–13,500 |

The decline from 2 to 21 origins is real; run-to-run spread is wider than the
2-to-6 step. A mesh with hundreds of active origins would spend most of its
write budget on dependency rows. Reducing that requires a compact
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
- Pending drain is relevance-gated: when no blocker origin has advanced past
  the per-instance fixpoint claim (clock, blocker origins, pending count,
  SQLite `data_version`), an unrelated batch does not decode the parked
  backlog; a drain that runs loads the pending set once (see
  `BENCHMARK_RESULTS.md`, 2026-12-14).

The winner index exists only while a table with a resolved (LWW or custom)
policy is registered; ReportOnly-only databases do not pay its write cost.

## Deliberate choices that affect these numbers

- The applied clock is written once per transaction with its final value, not
  once per operation.
- Lamport time is stored in the single `_replicord_state` row and advanced by
  both capture and apply. This costs one hot-row update per captured operation
  but guarantees that a write made after observing a remote operation wins over
  it; deriving it from the applied count allowed a causally later local write
  to tie with the operation it had just observed. The derivation scans the clock
  table, whose size is the number of known origins.
- Dependency vectors are stored row-wise. They are the price of exact missing
  dependency detection across more than two peers.
- Apply validates everything before the transaction starts, caches up to 128
  prepared statements, and borrows values instead of copying text and blobs
  into owned `rusqlite::Value`s.
- The pending queue keeps a cached `(count, bytes)` budget for the duration of
  one apply transaction. Pending drain is relevance-gated by a per-instance
  in-memory fixpoint claim (clock, blocker origins, pending count, SQLite
  `data_version`): when no blocker origin has advanced, the parked backlog
  is not fully decoded; when a drain does run, the pending set is loaded
  once and the fixpoint is resolved in memory.

## File-backed and soak results

`cargo run --release -p replicord --example perf_file` on the same host:
20,000 rows in one transaction at 16,439 rows/s; 500 single-row transactions at
0.16 ms/commit; reopen with 20,500 rows and log entries. This uses the default
rollback journal, not WAL.

`cargo run --release -p replicord --example soak -- 300` runs three file-backed
replicas with random inserts, updates, deletes, restarts, and sessions. It
completed 273,105 rounds and 48,064 sessions over 300 s, ended with 6,000 rows,
used 18.5 MiB RSS, and converged exactly. This is five minutes, not an
hours-long soak.

## Not measured yet

- Network throughput and latency. Loopback TCP, Unix-socket, WebSocket, and
  mutual-TLS sessions are covered functionally by end-to-end tests, not
  benchmarked.
- Multi-threaded writers sharing one connection. `Replica` is `Send` but not
  `Sync`; use one connection per thread or guard it with a mutex. Concurrent
  writer throughput is a planned benchmark.
- File-backed WAL-mode throughput. The default journal mode was measured:
  16,439 rows/s for a 20,000-row bulk commit and 0.16 ms per single-row
  `FULL` commit on this host. Storage-dependent; not a promise.
- Capture overhead on wide rows, blobs, and large multi-column updates.
