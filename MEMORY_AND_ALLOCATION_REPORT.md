# Memory and allocation report

Status: first measurement, 2026-12-08. This is a regression baseline, not a
claim that allocation behavior is optimal.

## Method

Environment: Oracle Cloud A1, 2× Arm Neoverse-N1, 11 GiB RAM, Ubuntu 26.04,
kernel 7.0.0-1017-oracle, rustc 1.99.1, bundled SQLite 3.54.1. Release profile.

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

## Results

| Path | Allocations | Requested bytes | Allocations/op | Bytes/op |
|---|---:|---:|---:|---:|
| Capture 10,000 inserts | 150,000 | 7,220,000 | 15.0 | 722 |
| Export 10,000 ops | 91,715 | 21,274,116 | 9.2 | 2,127 |
| Apply 10,000 ops | 170,097 | 11,698,141 | 17.0 | 1,170 |

Resident set after the run: 26,860 KiB. This includes both in-memory databases,
the operation log, decoded operations, and the binary.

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
