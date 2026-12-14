# Benchmark results

Status: updated 2026-12-14. Every number here was produced by a command in this
repository. No result is extrapolated or invented.

The 2026-12-08 sections below were measured on an Oracle Cloud Arm instance.
They are kept as historical record only: they are non-comparable with the
2026-12-14 local x86_64 numbers and are retired as a target. Do not compare
rates across machines.

## 2026-12-14 local x86_64 results

Interleaved A/B on this machine, 2026-12-14: the baseline was built from a
clean `a07ebdf` worktree and the two binaries were interleaved baseline, S1,
three rounds per side; medians are reported. A change is only treated as an
improvement when the median beats the baseline maximum over at least three
runs. Capture and export did not clear that bar; apply and LWW did.

| Item | Value |
|---|---|
| Machine | Local x86_64, Intel i5-1235U, 12 threads, 14 GiB RAM |
| OS | Ubuntu, kernel 7.0.0-48 |
| rustc / cargo | 1.100.0 |
| SQLite | bundled 3.54.1 (`libsqlite3-sys` 0.40.0) |
| Crate versions | rusqlite 0.43.0, postcard 1.2.0, serde 1.0.230 |
| Conditions | load average 1.5–2.8, powersave governor; not a quiet machine. `/tmp` is tmpfs |

```sh
cargo build --release -p replicord --examples
./target/release/examples/perf
./target/release/examples/alloc_profile
./target/release/examples/perf_file
./target/release/examples/soak -- 60
```

Workload is the same as the historical section: 20,000 single-row inserts
into a three-column table, capture in one transaction, export through the
public API, apply in batches of 512 to a second in-memory replica.

| Path | Baseline median | S1 median | Change |
|---|---:|---:|---:|
| Captured insert | 22,424 rows/s | 22,184 rows/s | -1.07% |
| Incremental export | 564,206 ops/s | 562,966 ops/s | -0.22% |
| Apply, report-only | 24,372 ops/s | 92,165 ops/s | 3.78x |
| Apply, LWW | 16,395 ops/s | 33,673 ops/s | 2.05x |

For context, an earlier six-run baseline on the same machine gave captured
21,937 rows/s, export 557,241 ops/s, apply 24,009 ops/s, and LWW 15,856 ops/s.
The interleaved medians above are the comparison for S1.

Harness caveats that apply to these numbers:

- `perf.rs` inserts captured rows with a per-row `Connection::execute`, so the
  capture rate includes application-side trigger-program recompilation per
  row. A prepared application statement probe measured 61k–64k rows/s; that is
  a single-source probe, not a gate result, and is recorded here only to show
  the harness cost.
- Export measures materialisation only. It includes no framing, network, or
  fsync cost.

Allocations, 10,000 rows, same count in every round:

| Path | Baseline allocations | S1 allocations | Baseline B/op | S1 B/op |
|---|---:|---:|---:|---:|
| Capture | 150,000 | 150,000 | 722 | 722 |
| Export | 91,719 | 91,719 | 2,127 | 2,127 |
| Apply | 170,097 | 190,099 | 1,170 | 1,386 |

Apply gained 2 allocations/op and 216 B/op. This is the rusqlite `Arc<str>`
cache key created per `prepare_cached`; it is an accepted, planned increase
and stayed under the 195,000 allocations / 1,450 B/op ceiling set for the
change. Capture and export allocations were unchanged and exact in every
round.

File-backed check (`perf_file`, interleaved): bulk 1.061 s baseline to
1.056 s with S1; per-row 0.050 s both. `/tmp` is tmpfs here, so this is not
an fsync measurement.

Tests and soak on the same build: 243 workspace tests passed (including 3
new), 262 passed with all features, `fmt` and `clippy` clean, and a 60 s
soak converged exactly (25,204 rounds, RSS 16,564 KiB).

### S2 update: report-only winner index (2026-12-14)

Independent interleaved S1-vs-S2 comparison on this machine, 2026-12-14:
the S1 binary was saved and the two binaries were interleaved, three rounds
per side; medians are reported. The environment is the one documented above
(i5-1235U, rustc 1.100.0, bundled SQLite 3.54.1); load average in this round
was 1.2–2.6. Update apply at 20,000 operations was measured with a scaled
copy of the build under `/tmp`, three runs.

| Path | S1 median (this round) | S2 median | Change |
|---|---:|---:|---:|
| Captured insert | 22,284 rows/s | 20,892 rows/s | -6.25% |
| Incremental export | 552,566 ops/s | 565,705 ops/s | +2.38% |
| Apply inserts, report-only | 92,691 ops/s | 78,542 ops/s | -15.26% |
| Apply, LWW | 33,618 ops/s | 33,475 ops/s | -0.43% |

Report-only update apply, new `perf.rs` line (N=1,000, 2,000 ops):

| Workload | Pre-fix | Post-fix (S2) |
|---|---|---|
| 1,000 rows | 189.0 us/op, 5,290 ops/s (median) | 32.1 us/op, 31,124 ops/s (median) |
| 20,000 rows | 3,234.7 us/op, 309 ops/s (single pilot, not a median) | 34.0 us/op, 29,420 ops/s (median, `/tmp` scaled copy, 3x) |

Query plans before and after: the report-only presence and column winner
queries went from `SCAN _replicord_ops` with a `TEMP B-TREE` to
`SEARCH _replicord_ops USING INDEX _replicord_ops_winner (table_name=? AND pk=?)`.

Allocations were identical to S1 (10,000 rows): capture 150,000 allocations
at 722 B/op, export 91,719 at 2,127 B/op, and apply 190,099 at 1,386 B/op.

Gate outcome, stated plainly: the insert-apply loss of -15.26% marginally
exceeded the pre-declared <=15% gate (threshold 78,787 ops/s vs measured
78,542 ops/s). S2 was accepted as-is on 2026-12-14 given the update/delete
fix (about 6x at 1,000 rows and about 95x at 20,000 rows) and that insert
apply at 78,542 ops/s remained 3.2x the original `a07ebdf` baseline median
of 24,372 ops/s.

Tests on the S2 build: 244 workspace tests passed, 263 passed with all
features, `fmt` and `clippy` clean.

### S3 update: `encode_row` clone removal (2026-12-14)

Independent interleaved S2-vs-S3 comparison on this machine, 2026-12-14,
same documented environment: the S2 and S3 binaries were interleaved,
three rounds per side; medians are reported. `values::encode_row` no longer
deep-clones the row before postcard encoding; the encoded output is
byte-identical (frozen wire tests pass).

Allocations, 10,000 rows, exact in every round:

| Path | S2 allocations | S3 allocations | S2 B/op | S3 B/op | Change |
|---|---:|---:|---:|---:|---|
| Capture | 150,000 | 110,000 | 722 | 521 | -26.7% allocations, -2,010,000 B/10k |
| Export | 91,719 | 91,719 | 2,127 | 2,127 | unchanged |
| Apply | 190,099 | 150,099 | 1,386 | 1,185 | -21% allocations |

Wall-clock medians were within ±5% on all paths: apply -3.09% time (faster),
capture +0.32% time, LWW +0.34% time, and the update line 32.0 to 32.2 us/op.
The S3 effect is an allocation reduction, not a wall-clock gain. The
baseline-insert control was on the fast side of the noise in this round
(-12% time on plain SQLite, ms-quantized), so no wall-clock gain is claimed.

Tests on the S3 build: 245 workspace tests passed (including 1 new
`encode_row` frozen-bytes unit test), 264 passed with all features, `fmt`
and `clippy` clean.

### Pending-drain gating (2026-12-14)

Same documented environment as above. Before the fix, unrelated 512-op
batches slowed as an unrelated parked backlog grew: median 6.35 ms with
0 parked grew to 30.53 ms with 19,999 parked, and parking chunks grew
from 1.9 ms to 17–26 ms. The fix gates the pending drain: a per-instance
fixpoint claim (clock, blocker origins, pending count, and SQLite
`data_version`) allows a drain only when a blocker origin has advanced
past the claim clock or the claim is absent or stale; when a drain runs,
the pending set is loaded once and the fixpoint is resolved in memory.
The claim is invalidated on rekey, unregister, snapshot import and
merge, and open. The documented worst case is an external commit between
the pragma read and `BEGIN IMMEDIATE`, which delays a drain by one batch
and never stalls it permanently (verified).

Measured with the `pending_drain` example (3 repetitions, plus an
independent verifier at 1 repetition, twice), median unrelated 512-op
batch:

| Parked backlog | Pre-fix median | Post-fix |
|---|---:|---:|
| 0 (control) | 6.35 ms | 6.22–6.38 ms |
| 99 parked (B) | — | ~6.25 ms |
| 19,999 parked (A) | 30.53 ms | 7.55–7.69 ms (1.19–1.24x control; gate <=12.7 ms / 2x, PASS) |

Parking chunks were flat post-fix (first/last ~1.9/1.4 ms, against
1.9 ms growing to 17–26 ms pre-fix). Unblocking with a single operation
took 314–322 ms and drained the backlog exactly (`applied=20000`,
`drained=19999`, `pending=0`, rows exact).

Tests on this build: 250 workspace tests passed (including 5
`pending_drain` tests, among them a dual-handle swap regression and a
`data_version` own-write assertion), 268 passed with all features at
gate verification, `fmt` and `clippy` clean. Perf insert paths were
unchanged (interleaved against S3 within ~1–3%).

### V1 update: borrowed deps insert (2026-12-14)

Independent interleaved `a6fc495`-vs-V1 comparison on this machine,
2026-12-14, same documented environment as above: the two binaries were
interleaved, three rounds per side; medians are reported. The change makes
the dependency-row insert use borrowed parameters instead of building owned
`Vec<Value>` parameters (no per-dependency `to_vec` clones) in a multi-row
insert, with the SQL cached per arity (at most 64 retained statements, a
bound of about 56 KiB). The generated SQL is byte-identical to before.

| Path | `a6fc495` median (this round) | V1 median | Change |
|---|---:|---:|---:|
| Captured insert | 20,706 rows/s | 20,691 rows/s | -0.07% |
| Incremental export | 525,103 ops/s | 562,281 ops/s | +7.08% (session variance) |
| Apply inserts, report-only | 75,838 ops/s | 81,448 ops/s | +7.40% |
| Apply, LWW | 33,001 ops/s | 33,502 ops/s | +1.52% |
| Apply with ~20 dependencies (dedicated harness, deps median 20) | 28,429 ops/s | 36,659 ops/s | +28.95% |

The secondary `captured_with_20_origins` line showed a -6.29% median in this
round on a capture path this change cannot affect; that 2k sub-benchmark is
known to be high-variance and round 3 was an outlier, so no capture effect
is claimed from it.

Allocations, 10,000 rows, exact in every round:

| Path | `a6fc495` allocations | V1 allocations | `a6fc495` B/op | V1 B/op | Change |
|---|---:|---:|---:|---:|---|
| Capture | 110,000 | 110,000 | 521 | 521 | unchanged |
| Export | 91,719 | 91,719 | 2,127 | 2,127 | unchanged |
| Apply | 150,158 | 90,168 | 1,186 | 691 | -6.0 allocations/op (-40% allocations) |

Tests on the V1 build: 251 workspace tests passed, 270 passed with all
features, `fmt` and `clippy` clean.

## Environment (2026-12-08, historical)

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
|---|---|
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
