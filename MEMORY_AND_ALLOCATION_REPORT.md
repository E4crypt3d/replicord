# Memory and allocation report

Status: first measurement, 2026-12-08; updated 2026-12-14 for the statement
caching change and the `encode_row` clone removal. This is a regression
baseline, not a claim that allocation behavior is optimal. The 2026-12-08
Arm numbers are historical and
non-comparable with the 2026-12-14 local x86_64 numbers below.

## Method

Environment (2026-12-08, historical): Oracle Cloud A1, 2× Arm Neoverse-N1,
11 GiB RAM, Ubuntu 26.04, kernel 7.0.0-1017-oracle, rustc 1.99.1, bundled
SQLite 3.54.1. Release profile.

```sh
cargo run --release -p replicord --example alloc_profile
```

The example installs a process-wide counting global allocator. Counts include
SQLite, rusqlite, postcard, and test-harness allocations, not only Replicord's.
It reports allocations and requested bytes; it does not attribute them to a call
site and does not measure peak heap. Resident set is read from
`/proc/self/status`.

Workload: 10,000 rows of `(INTEGER PRIMARY KEY, TEXT, BLOB(64))`, in-memory
source and target, report-only policy, apply in batches of 512.

## Results (2026-12-08, historical)

| Path | Allocations | Requested bytes | Allocations/op | Bytes/op |
|---|---:|---:|---:|---:|
| Capture 10,000 inserts | 150,000 | 7,220,000 | 15.0 | 722 |
| Export 10,000 ops | 91,715 | 21,274,116 | 9.2 | 2,127 |
| Apply 10,000 ops | 170,097 | 11,698,141 | 17.0 | 1,170 |

Resident set after the run: 26,860 KiB. This includes both in-memory databases,
the operation log, decoded operations, and the binary.

## Statement caching update (2026-12-14, local x86_64)

Same `alloc_profile` workload (10,000 rows), interleaved baseline (`a07ebdf`)
and S1 builds, three rounds per side, on the local machine described in
`BENCHMARK_RESULTS.md`. Counts below were identical in every round; they are
exact, not sampled estimates.

| Path | Baseline allocations | S1 allocations | Baseline B/op | S1 B/op |
|---|---:|---:|---:|---:|
| Capture | 150,000 | 150,000 | 722 | 722 |
| Export | 91,719 | 91,719 | 2,127 | 2,127 |
| Apply | 170,097 | 190,099 | 1,170 | 1,386 |

Apply gained 2 allocations/op and 216 B/op, from the rusqlite `Arc<str>`
cache key created per `prepare_cached`. This increase was planned and
accepted for the change; it stayed under the 195,000 allocations / 1,450 B/op
ceiling set for it. Capture and export were unchanged. Peak heap was not
measured in this update either.

## Encode-row clone removal update (2026-12-14, S3, local x86_64)

Same `alloc_profile` workload (10,000 rows), interleaved S2 and S3 builds,
three rounds per side, on the local machine described in
`BENCHMARK_RESULTS.md`. Removing the deep clone of the row in
`values::encode_row` before postcard encoding (output byte-identical) gave:

| Path | S3 allocations | S3 B/op | Allocations/op |
|---|---:|---:|---:|
| Capture | 110,000 | 521 | 11.0 |
| Export | 91,719 | 2,127 | 9.2 (unchanged) |
| Apply | 150,099 | 1,185 | 15.0 |

Counts were exact in every round (capture down from 150,000 at 722 B/op;
apply down from 190,099 at 1,386 B/op; export unchanged). Peak heap was
still not measured in this update.

## Borrowed deps insert update (2026-12-14, V1, local x86_64)

Same `alloc_profile` workload (10,000 rows), interleaved `a6fc495` and V1
builds, three rounds per side, on the local machine described in
`BENCHMARK_RESULTS.md`. The dependency-row insert now uses borrowed
parameters instead of building owned `Vec<Value>` parameters (no
per-dependency `to_vec` clones), with the SQL cached per arity. Counts were
exact in every round:

| Path | V1 allocations | V1 B/op | Allocations/op |
|---|---:|---:|---:|
| Capture | 110,000 | 521 | 11.0 (unchanged) |
| Export | 91,719 | 2,127 | 9.2 (unchanged) |
| Apply | 90,168 | 691 | 9.0 |

Apply fell by 6.0 allocations/op against S3 (15.0/op, 1,185 B/op), from
150,158 allocations at 1,186 B/op in the `a6fc495` side of this round;
capture and export allocations were unchanged. Peak heap was still not
measured in this update.

Interpretation, with uncertainty stated:

- Capture is about 15 allocations per row. A row insert plus operation log,
  dependency rows, clock and Lamport updates, and SQLite page work account for
  most of it. This is a count, not an attribution.
- Export is about 9 allocations per operation and 2.1 KiB requested per
  operation for this row shape. Decoding the row, dependencies, and the `Op`
  structure are included.
- Apply is about 17 allocations per operation, including the insert, log row,
  dependency rows, and clock updates.
- These numbers are process-wide. A change of ±10% is within noise on this VM.
- Peak heap and fragmentation were not measured: DHAT, heaptrack, Valgrind
  Massif, and Intel VTune are not installed in this environment. A future run
  with DHAT should record `t-gmax`, total blocks, and hot allocation sites.

## Bounds that constrain allocation

| Surface | Bound | Enforcement |
|---|---|---|
| Frame | 16 MiB default, checked before allocation | `read_frame`, `Message::decode` |
| WebSocket message | configurable, checked before payload allocation | `WebSocketStream::recv_binary` |
| Operations per message | 65,536 hard | `Message::validate`, `apply_ops` |
| Operations per batch | 512 default | `SyncConfig` |
| Export bytes | frame budget | `ReplicaStore::ops_after` |
| Dependencies per operation | 4,096 | `Op::validate` |
| Summary entries | 4,096 | `Message::validate` |
| Parked operations | 100,000 and 64 MiB | `ReplicaConfig`, typed error |
| Remembered peers | 4,096 | `ReplicaConfig`, typed error |
| Identifier length | 128 bytes | registration and validation |
| Row / value size | 8 MiB | capture UDF and validation |
| Conflicts per read | 1,000 (`conflicts_page`) | SQL `LIMIT` |

Oversized length prefixes are rejected before `Vec` allocation. A declared
WebSocket length above the message ceiling is rejected before the payload is
read. Postcard decoding is bounded by the frame size; no decompression is
performed, so there is no decompression-bomb path.

## Long-running behavior

- The operation log grows with writes until `prune_history` is called. That is
  deliberate; pruning is peer-aware and keeps winners.
- The conflict table grows until the application dismisses or clears entries.
  Reads can be paged.
- The pending table is bounded by count and bytes; an operation that does not
  fit is refused with a typed error rather than parked.
- `_replicord_peers` is bounded by `max_known_peers`.
- Interrupted transfers roll back the apply transaction; decoded frames and
  batches are dropped. No partial batch is retained.
- No custom allocator is used in the library. The counting allocator exists only
  in a development example.

## Known gaps

- No peak-heap, fragmentation, or retained-memory measurement.
- No measurement of a large backlog, a 100k-operation catch-up, or a long soak.
- Allocation counts are process-wide, not path-attributed.
- No Windows or macOS allocation measurement.
- Miri cannot execute SQLite FFI; the allocation examples are native only.

Next measurements: DHAT or heaptrack on a release binary, a 100k-op catch-up
with RSS sampled every second, and an allocation comparison before/after a
dependency-vector encoding change.
