# Changelog

All notable changes are recorded here. The format follows Keep a Changelog and
the crate follows semantic versioning once 1.0 is reached.

## Unreleased

### Performance

Replication is noticeably faster, and two operations that used to slow down
sharply as a database grew are now flat. The numbers below were measured on
the same machine before and after this change (2026-12-14, Intel i5-1235U,
release build, in-memory databases, 20,000 rows unless noted; interleaved
runs, medians). Your hardware and workload will vary — see
`BENCHMARK_RESULTS.md` for the exact method:

| Operation | Before | After | Change |
|---|---|---|---|
| Applying inserted rows (report-only) | ~24,000/s | ~81,000/s | about 3.3× faster |
| Applying inserted rows (last-writer-wins) | ~16,000/s | ~33,000/s | about 2.1× faster |
| Applying updates on a 20,000-row history (report-only) | ~300/s | ~29,000/s | about 95× faster |
| Receiving a batch while 20,000 operations wait for a missing dependency | ~31 ms per 512 operations | ~8 ms per batch | about 4× less wasted work |
| Recording your own writes | ~22,000/s | ~21,000/s | roughly unchanged |
| Sending operations to a peer | ~557,000/s | ~566,000/s | roughly unchanged |
| Allocations when recording writes | 15 per row, 722 bytes/row | 11 per row, 521 bytes/row | about 27% fewer |
| Allocations when applying rows | 17 per row, 1,170 bytes/row | 9 per row, 691 bytes/row | fewer allocations and bytes |

What changed, in plain terms:

- Applying a peer's changes no longer recompiles the same SQL statements for
  every row. Statements are now prepared once and reused, including for
  updates, deletes, conflicts, and the internal operation-log and
  waiting-queue writes. This is the main reason applying rows is 2–3 times
  faster.
- Updates and deletes applied in report-only mode used to scan the entire
  operation history for every operation, so they got slower the larger the
  database grew (about 91 times slower per update on a 20,000-operation
  history than on a 1,000-operation one). The winner index is now always
  maintained, including for report-only databases, so updates and deletes
  stay fast at any history size. Keeping that index costs a little speed on
  pure inserts (about 15% of the applying-insert rate, about 6% of recording
  writes) in exchange for removing the slowdown.
- While operations are parked waiting for a missing dependency, every
  incoming batch used to re-read and decode the whole waiting queue, even
  when the batch could not unblock anything. Parked operations are now only
  rechecked when a dependency they actually wait for has advanced, so other
  sync work runs at normal speed during a backlog. Parked operations still
  apply in the same order, with the same reports, once the missing
  dependency arrives.
- Recording and applying rows now encode rows without first deep-copying
  them, which cuts allocations per row (table above) with byte-identical
  stored encoding.
- Recording an operation's dependency rows no longer copies data per
  dependency. The biggest effect shows when many peers are involved:
  applying operations with around 20 dependencies is about 29% faster.

No wire-protocol or storage-format changes: existing databases open
unchanged (the winner index is created on first open if missing), and peers
running older builds interoperate as before.

### Fixed

- Peer progress recorded from `Ack` messages, and the push cursor taken from a
  handshake summary, are now capped at what this replica actually holds. A peer
  that claimed operations this replica never produced could previously inflate
  its recorded progress, and peer-aware pruning could then delete history the
  peer still needed. Handshake progress already had this cap; batches did not.

## 0.1.0 — 2026-12-08

First public release. Replicord 0.1.0 provides transactional change capture,
exact version-vector replication, report-only and opt-in last-writer-wins
conflict handling, logical snapshot onboarding, and TCP, mutual-TLS,
WebSocket, Unix-socket, and stdio transports. Wire protocol v1 and metadata
schema v5 are frozen for this release.

### Fixed

- Last-writer-wins inserts no longer discard a concurrent column update with a
  newer stamp. Replacing a row now merges per column, so delivery order does
  not change the result. This is a convergence fix and changes LWW insert
  behavior for existing data.
- LWW update, delete, and custom-resolver paths now refuse a row that exists
  without logged or baseline provenance, instead of overwriting or deleting it.
  The operation is recorded as `row exists outside the replication log`.
- Operations recorded as conflicts are excluded from presence and column
  winner comparisons. They did not write the row, so treating them as
  provenance let a second refused overwrite succeed.
- Report-only deletes now compare the local row with the operation's before
  image and refuse a row with no captured provenance. Report-only updates
  refuse a row with no provenance as well. A remote delete can no longer
  silently remove a local row that was never replicated or that changed since
  the delete was captured.
- `Replica::rekey` now refuses an identity recorded as a known peer, a parked
  (pending) origin, or a retained-history boundary, in addition to identities
  that authored operations or snapshot stamps. Reusing a live peer identity
  cannot be reconciled.
- Opening a database with a mismatched identity now fails before metadata
  migration. Previously a refused open could migrate a v1 database to v5.
- Mixed-origin export no longer under-fills a batch when one origin has fewer
  operations than its fair share; the remaining capacity is used by other
  origins.
- The Cloudflare Worker relay sets `binaryType = "arraybuffer"` before
  accepting the WebSocket, rejects non-ArrayBuffer messages, and reports an
  origin-connect failure instead of throwing. Current Workers compatibility
  dates deliver binary messages as `Blob` by default; the previous example
  would have sent zero bytes.
- Documentation now records the current Workers WebSocket message limit
  (32 MiB, observed 2026-12-08), the free-plan request/CPU/memory limits, and
  the restriction on outbound TCP to localhost, private network addresses, and
  Cloudflare IP ranges, which includes Cloudflare-proxied and Tunnel hostnames.
  The earlier 1 MiB statement was stale.

### Changed

- `MessageStream`/`ReplicaStore::ops_after` gained a byte budget so a single
  batch cannot exceed the frame budget in memory. Custom store implementations
  must accept the new parameter. The crate is pre-1.0, so this is not a semver
  guarantee yet.
- The facade now re-exports the SQLite error type as `SqliteError`.

### Added

- Transactional capture: per-table triggers write operation rows in the same
  SQLite transaction as the business change, with a connection-scoped echo
  guard.
- Operation log with `(origin peer, counter)` identity, contiguous applied
  prefixes, normalized dependency vectors, and a bounded pending buffer.
- Deterministic apply: idempotent dedupe, dependency-gated ordering, typed
  validation, and `BEGIN IMMEDIATE` transactions.
- Two-phase sync state machine over a transport-neutral `MessageStream`, with
  bounded batches, durable acknowledgements, abort frames, and stall detection.
- Conflict handling: report-only by default, opt-in per-column last-writer-wins
  with `(lamport, origin, counter)` ordering, and named custom resolvers.
- Persisted merge policy, included in the replicated-schema fingerprint.
- Optional TCP + mutual TLS transport with pinned self-signed Ed25519
  certificates, ALPN `replicord/1`, and transport identity bound to the
  protocol handshake.
- Plain TCP, Unix-domain socket, and stdio carriers with connect/read/write
  timeouts, TCP_NODELAY, and explicit frame limits, so WireGuard, SSH,
  `cloudflared`, `socat`, and process-pipe tunnels need no adapter code.
- WebSocket transport (RFC 6455) with client and server handshakes,
  `replicord/1` subprotocol negotiation, optional bearer authorization,
  ping/pong, close handling, and masking; usable over TLS for `wss`.
- Cloudflare Worker relay example that forwards WebSocket messages to a TCP
  listener with backpressure and an optional shared token.
- Public-CA TLS client (`tls-public`) using the operating system trust store,
  with an explicit-root variant for private CAs and tests. It carries no pinned
  replica identity, unlike mutual TLS.
- Metadata versioning with a v1 -> v2 -> v3 migration (v3 stores the Lamport
  counter so a write made after observing a remote write always outranks it);
  open-time clock/log consistency check; peer-aware history pruning; metadata
  reset for recovery.
- In-memory transport, fault injection, property tests for shuffled delivery
  and LWW order independence, and hostile-frame fuzzing.
- End-to-end tests with independent file databases over loopback TCP, Unix
  sockets, WebSocket, mutual TLS, and WebSocket inside mutual TLS, plus a
  randomized four-peer mesh with restarts.
- Export and pending buffers are bounded in bytes as well as operation count;
  a parked operation that cannot fit the byte budget is refused with a typed
  resource-limit error.
- Per-table SQL is built once, the prepared-statement cache holds up to 128
  statements for wide schemas, and query parameters borrow text and blob values
  instead of copying them.
- Bounds on remembered peer progress (`max_known_peers`) and paged conflict
  reads (`conflicts_page`) so neither table can be loaded or grown without a
  ceiling.
- Decoding rejects trailing bytes after a valid message envelope instead of
  silently ignoring them.
- `Replica::unregister_table` removes capture triggers, registration, and
  parked operations for a table before it is dropped or renamed, without
  deleting its logged history.
- Opening a database reinstalls missing capture triggers, so a dropped trigger
  cannot silently stop capturing writes.
- Reusing an operation id with a different payload is ignored and counted as a
  duplicate; the first accepted operation is immutable.
- Crash tests SIGKILL a child process before and after commit and verify SQLite
  recovery and log consistency on reopen. These are process-kill tests, not
  power-loss tests.
- `Replica::rekey` gives a consistent database copy a new identity for manual
  onboarding. It refuses an identity that already authored operations in the
  copy. It is not a synchronization path and must not be used on a live writer.
- A session whose peer needs a pruned prefix aborts both sides with
  `HistoryPruned` instead of leaving the peer waiting.
- Logical snapshots for fresh replicas: `Replica::snapshot`,
  `Replica::import_snapshot`, and `Snapshot::encode/decode`. Rows carry
  presence and per-column winning stamps; deleted rows are carried as
  tombstones. LWW decisions compare baseline and logged stamps. Import is
  transactional and refuses non-empty targets.
- `Replica::merge_snapshot` merges LWW rows into a replica with local rows,
  never deletes absent local rows, and refuses unsafe targets.
- Metadata v5 adds baseline tables. Migration from v1–v4 is automatic.
- Metadata v4 records the per-origin pruning boundary, so `ops_after` rejects a
  peer that needs a deleted prefix even when old LWW winner operations were
  retained. Migration from v1/v2/v3 is automatic.
- Lamport capture saturates at `i64::MAX` instead of overflowing, so a peer
  that sends a maximal Lamport cannot block later local writes.
- `ops_after` now returns `Error::HistoryPruned` when a peer needs operations
  below the retained prefix, instead of silently sending a suffix that cannot
  apply.
- Primary-key columns with a non-BINARY collation (`NOCASE`, `RTRIM`, custom)
  are rejected at registration; they make distinct byte strings share row
  identity.
- Custom resolver panics become `Error::ResolverPanicked` and roll back the apply
  transaction instead of unwinding through SQLite.
- Duplicate or parked operations can no longer advance the local Lamport
  clock; only operations that are actually logged raise it.
- A parked operation that also arrives in the same batch is recognized as a
  duplicate instead of aborting the batch on a counter mismatch.
- Capture tests for quoted/Unicode identifiers, primary-key moves, no-op
  writes, boundary values, and invalid UTF-8 rollback.
- Runnable TCP and WebSocket two-peer examples.
- Documentation: architecture, protocol, conflicts, security, transports,
  recovery, limitations, measured performance.
