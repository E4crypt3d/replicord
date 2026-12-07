# Benchmark results

Status: 2026-12-08. Every number here was produced by a command in this
repository. No result is extrapolated or invented. Ranges include observed
run-to-run spread on a shared VM.

## Environment

| Item | Value |
|---|---|
| Machine | Oracle Cloud A1 free instance |
| CPU | 2× Arm Neoverse-N1 |
| RAM | 11 GiB |
| OS | Ubuntu 26.04.1 LTS |
| Kernel | 7.0.0-1017-oracle |
| rustc | 1.99.1 (58cf8f9c3 2026-10-13), release profile |
| SQLite | bundled 3.54.1 (`libsqlite3-sys` 0.40.0) |
| Storage | in-memory SQLite for the throughput benchmark |
| Crate versions | rusqlite 0.43.0, postcard 1.2.0, serde 1.0.229 |

## Commands

```sh
cargo run --release -p replicord --example perf
cargo run --release -p replicord --example alloc_profile
cargo run --release -p replicord --example query_plans
```

Workload: 20,000 single-row inserts into a three-column table with an
`INTEGER PRIMARY KEY`. Capture is measured inside one transaction. Export reads
all operations through the public API. Apply sends them in batches of 512 to a
second in-memory replica. LWW apply uses the same rows and operation order.

## Throughput

Quiet runs (no concurrent compilation or test load):

Three consecutive quiet runs on 2026-12-08 (median in bold text, range in
parentheses):

| Path | Time | Rate |
|---|---|---|
| Raw SQLite insert | 0.049–0.066 s | **390k** (303k–405k) rows/s |
| Captured insert, report-only | 1.206–1.267 s | **16.4k** (15.8k–16.6k) rows/s |
| Incremental export | 0.031–0.033 s | **622k** (606k–643k) ops/s |
| Apply, report-only | 1.068–1.258 s | **17.7k** (15.9k–18.7k) ops/s |
| Apply, LWW | 1.734–1.759 s | **11.4k** (11.4k–11.5k) ops/s |

The LWW rate is lower than an earlier run; the winner-index lookup and the
shared VM both contribute. Treat the median as the number to compare against.

One run executed while the nightly toolchain and Miri were being installed:

```text
baseline insert: 20000 rows in 0.130s (154431 rows/s)
captured insert: 20000 rows in 3.397s (5888 rows/s, 26.23x baseline)
export: 20000 ops in 0.032s (633463 ops/s)
apply: 20000 ops in 1.821s (10985 ops/s)
captured insert with 1 known origins: 8297 rows/s
captured insert with 5 known origins: 15142 rows/s
captured insert with 20 known origins: 10097 rows/s
apply LWW: 20000 ops in 2.931s (6823 ops/s)
```

That run is retained to show how strongly a shared VM can distort wall-clock
measurements. It is not used as a baseline.

## Capture scaling with known origins

| Known origins | Captured inserts/s (three quiet runs) |
|---|---|---|
| 1 (self only) | 16.4k–17.1k |
| 5 | 14.9k–15.4k |
| 20 | 10.7k–11.4k |

Each captured operation writes one dependency row per origin with applied work.
The decline is measurable; it is the main scaling limit of the current log
format.

## Allocations

`cargo run --release -p replicord --example alloc_profile`, 10,000 rows:

| Path | Allocations | Bytes | Allocations/op | Bytes/op |
|---|---:|---:|---:|---:|
| Capture | 150,000 | 7,220,000 | 15.0 | 722 |
| Export | 91,715 | 21,274,116 | 9.2 | 2,127 |
| Apply | 170,097 | 11,698,141 | 17.0 | 1,170 |

RSS after the run: 26,860 KiB. Counts are process-wide and include SQLite.
Peak heap and fragmentation were not measured.

## Query plans

`cargo run --release -p replicord --example query_plans` on SQLite 3.54.1:

```text
export by origin and counter:
  SEARCH _replicord_ops USING COVERING INDEX sqlite_autoindex__replicord_ops_1 (origin_id=? AND counter>? AND counter<?)
presence winner:
  SEARCH _replicord_ops USING INDEX _replicord_ops_winner (table_name=? AND pk=?)
column winner:
  SEARCH _replicord_ops USING INDEX _replicord_ops_winner (table_name=? AND pk=?)
operation dependencies by origin:
  SEARCH _replicord_op_deps USING INDEX sqlite_autoindex__replicord_op_deps_1 (origin_id=? AND counter>? AND counter<?)
pending usage:
  SCAN _replicord_pending
conflicts, newest first:
  SCAN _replicord_conflicts
```

The pending scan runs once per apply batch. Conflicts are ordered by rowid and
paged in the public API.

## Interpretation

- Capture is dominated by SQLite statement work: the operation row, dependency
  rows, clock update, Lamport update, and the row encoder. The raw insert is not
  a useful target.
- LWW adds a winner-index lookup per operation; for a pure-insert workload it
  costs roughly 40–50% of apply time.
- Export is fast because the operation table's autoindex is covering and only
  the missing prefix is read.
- The stored Lamport counter adds one hot-row update per capture. Its effect is
  inside the run spread on this VM and occasionally about 15%.
- The allocation profile is consistent with per-operation statement and row
  materialization; no single dominant allocation site has been identified yet.
  A DHAT run is required before changing the layout.

## Not measured

- Network throughput or latency for TCP, WebSocket, TLS, or a Worker relay.
- Single-operation latency, 100k-operation catch-up, and three-peer mesh time.
- File-backed WAL mode; the file benchmark used the default journal mode.
- Peak heap, fragmentation, retained memory after a session.
- Serialization and deserialization in isolation.
- Disk growth per operation and prune duration.
- Windows, macOS, or x86_64 hardware.

These are tracked as P-08 through P-18 in `PERFORMANCE_PLAN.md`.

## Reproducing

Any published number must be accompanied by the machine, Rust/SQLite versions,
command, and run count. Do not compare across machines. Do not treat a single
run as a regression: the same binary varied by more than 2× on this VM during
concurrent compilation.

## File-backed durability

Command: `cargo run --release -p replicord --example perf_file` (bundled SQLite,
`synchronous=FULL`, temporary directory on the machine's local disk).

| Workload | Result |
|---|---|
| 20,000 rows in one transaction | 1.217 s, 16,439 rows/s |
| 500 rows, one transaction each | 0.081 s, 0.16 ms/commit, 6,180 rows/s |
| Reopen | 20,500 rows and 20,500 logged ops, 6.0 MiB database |

The bulk rate is close to the in-memory capture rate because it pays one commit.
The per-transaction number is the durability cost an application pays per write.
It is storage-dependent and is not a promise for other disks.

## Fuzzing

Command: `cargo +nightly fuzz run message -- -max_total_time=60 -rss_limit_mb=2048`.

1,528,923 executions in 61 s, no crash or assertion failure. The target covers
`Message::decode`, re-encode/decode stability, and the envelope path. It does not
cover the SQLite store or the transport handshakes.

## Soak

Command: `cargo run --release -p replicord --example soak -- 60`.

| Duration | Rounds | Sessions | Rows | Round rate | Peak RSS | Convergence |
|---|---:|---:|---:|---:|---:|---|
| 60 s | 77,892 | 14,761 | 5,996 | 1,298/s | 17,372 KiB | Exact |
| 300 s | 273,105 | 48,064 | 6,000 | 910/s | 18,516 KiB | Exact |

The soak writes, updates, and deletes random rows on three file-backed replicas,
restarts a replica at random, and synchronizes random pairs. It proves bounded
memory and convergence for this workload and duration, not for hours or millions
of operations.
