# Changelog

All notable changes are recorded here. The format follows Keep a Changelog and
the crate follows semantic versioning once 1.0 is reached.

## 0.1.0 — unreleased

First implementation of the replication engine.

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
