# Limitations

These are deliberate boundaries of the current implementation, not to-do notes.
Each one names what happens and what the application must do instead.

## Platform support

The core and SQLite crates target desktop, server and mobile platforms wherever
a supported Rust toolchain and SQLite build run; use one connection per thread
or guard a shared connection with a mutex. WASM is not verified and is not
claimed as supported. Optional transports may have narrower runtime
requirements, which are stated in `docs/transports.md`.

## Capture

1. **Writes must use a Replicord-managed connection.** Capture triggers call
   connection-scoped SQL functions. A write from another connection fails with
   `no such function: replicord_capture_enabled` instead of being silently
   missed. Open the database once through `Replica` and share that connection.
2. **Locally generated primary keys collide across replicas.** If two replicas
   insert different rows and SQLite assigns the same `INTEGER PRIMARY KEY`, the
   second insert cannot be applied and is recorded as a conflict. Applications
   that create rows on several replicas must assign globally unique keys
   themselves (UUID, ULID, or a peer-scoped id).
3. **`INSERT OR REPLACE` needs `recursive_triggers`.** With the default option
   off, SQLite does not fire delete triggers for the implicit delete, so the
   replaced row is not captured. Set
   `ReplicaConfig { recursive_triggers: true, .. }` to capture it, or write an
   explicit `DELETE` plus `INSERT`.
4. **TEXT values must be valid UTF-8.** SQLite's C API can store arbitrary bytes
   in a TEXT column; such a write fails at capture with a typed error rather
   than being replicated with a different storage class.
5. **Replicord owns triggers named `_replicord_cap_*`.** Registering a table
   replaces those triggers. Do not create application triggers with that
   prefix on a replicated table.
6. **Schema changes require re-registration.** Registering a table stores a
   shape fingerprint. Opening a database whose registered tables changed fails
   with a typed `SchemaDrift` error; alter the schema through a deliberate
   migration and register again. Peers with different replicated schemas
   refuse to synchronize.
7. **Dropping or renaming a replicated table requires unregistering it first.**
   `Replica::unregister_table` removes the capture triggers, registration, and
   any parked operations for the table, but keeps its logged history. Do this
   on every replica before dropping the table, then register the replacement if
   one exists. A peer that still has the table registered will refuse to
   synchronize after the fingerprint changes.

## Supported schema shapes

- Ordinary tables (rowid or `WITHOUT ROWID`) with a single or composite primary
  key whose columns are `NOT NULL` (an `INTEGER PRIMARY KEY` is exempt because
  SQLite never makes it null). Primary-key columns must use the `BINARY`
  collation; `NOCASE` and `RTRIM` are rejected.
- Virtual tables, tables without a primary key, and tables with a nullable
  primary key are rejected at registration with a typed error.
- Generated columns are not replicated; they are recomputed locally. Their
  expressions must be deterministic across replicas.
- Foreign keys and `UNIQUE`/`CHECK` constraints can reject an incoming
  operation. The rejection is persisted as a conflict; it is not applied.
- A constraint declared `ON CONFLICT ROLLBACK` aborts the whole apply
  transaction. Avoid that conflict resolution on replicated tables.

## Convergence

- The default policy is report-only. Concurrent updates to the same column are
  persisted as conflicts, not merged, and the local value is kept.
- Opt-in last-writer-wins is deterministic: the greatest
  `(lamport, origin peer, counter)` wins. It converges for concurrent updates,
  inserts, deletes, and re-inserts. Under LWW a concurrent delete beats an
  update, and an update cannot resurrect a deleted row; a later insert can.
- Custom resolvers run only for column updates (presence conflicts use the LWW
  rule). A resolver must be deterministic: the same context must always yield
  the same decision on every replica, or convergence is lost.
- Policies are part of the replicated schema fingerprint. Peers whose policies
  differ refuse to synchronize.
- Nothing is silently discarded: every rejected or superseded operation stays in
  the log and, when rejected, in `_replicord_conflicts`.
- There are no first-class counter, set, text, list or fractional-index CRDT
  column types. An LWW scalar cannot merge concurrent increments; store an
  append-only log and aggregate it, or supply a deterministic custom resolver.
  An ordered list can use an ordinary order column under LWW. New merge
  behavior can be added later as an opt-in, versioned policy through the
  registry; doing so does not change the SQL row model or the base protocol.

## Operations

- **One replica connection, one sync session at a time.** `Replica` is `Send`
  but not a thread-safe shared handle; use one connection per thread or guard it
  with a mutex. Apply refuses to start inside an application transaction.
  The pending-drain fixpoint claim is per-`Replica`-instance and held in
  memory; a simultaneous second handle on the same file is unsupported, as
  above. Even so, the SQLite `data_version` guard prevents a permanent
  drain stall in sequential dual-handle swaps (regression-tested); the
  worst case is a one-batch delay. This is not concurrent dual-handle
  support.
- **Remembered peer progress is bounded** (`max_known_peers`, 4096 by default).
  A peer that reaches the bound stops the session with a typed resource-limit
  error; update of an already known peer continues to work.
- **Conflicts are stored until dismissed.** `conflicts()` loads the whole table;
  `conflicts_page(limit, after_id)` returns at most 1,000 rows per call for
  large tables. Call `dismiss_conflict` or `clear_conflicts` when the
  application has handled them.
- **Pending is bounded by count and bytes** (`max_pending_ops`, 100,000, and
  `max_pending_bytes`, 64 MiB, by default). Reaching either bound aborts the
  apply transaction with a typed resource-limit error instead of growing
  without limit; an operation that cannot fit the byte budget is refused
  rather than parked.
- **A peer missing a third-party dependency stalls the phase.** The operations
  stay pending and are applied after a session with a replica that holds the
  missing dependency. This is reported as `SyncReport::stalled`; no progress is
  claimed and nothing is dropped.
- **History pruning is explicit and peer-aware.** `prune_history` deletes only
  operations already applied by every known peer, retains a window per origin,
  and keeps the winning operation of rows under resolved policies. Call it with
  a deliberate `PrunePolicy`; a peer that has not reported progress blocks
  pruning. A replica that has never synchronized is not known, so it cannot
  lower the safe prefix: bootstrap new replicas before pruning, or retain enough
  history for them. `Replica::snapshot` and `import_snapshot` can seed a fresh
  replica; `merge_snapshot` can merge LWW rows into a target with local rows.
  Import refuses a non-empty target, and merge refuses a target with pending
  operations, a pruning boundary, an existing baseline, or overlapping rows
  without provenance. A snapshot clone cannot serve history below its base
  vector. A manual seed from a consistent copy uses `Replica::rekey` (see
  `docs/recovery.md`); it is not part of ordinary sync and the copy must not be
  taken from a live writer.
- **Transport security is the application's choice.** Plain TCP, Unix-socket,
  stdio, and any `Read + Write` carrier are built in and unauthenticated.
  Enable `tls` for mutual TLS with pinned certificates, or `websocket` for
  browser-facing relays. A custom `MessageStream` is the trust boundary: either
  authenticate it and implement `authenticated_peer`, or terminate TLS in front
  of it. The protocol's peer id alone is an assertion, not a proof.
- **WebSocket relays have message limits.** Cloudflare Workers limit a
  WebSocket message to 32 MiB (observed 2026-12-08), so set `max_frame_bytes`
  and `WebSocketConfig::max_message_bytes` to at most that value, or a large
  operation fails with a typed frame-too-large error. The free plan also allows
  100,000 requests/day, 10 ms CPU, and six simultaneous outgoing connections
  per request; one session is one request and one TCP socket. Workers cannot
  reach `localhost`, private network addresses, or Cloudflare IPs. A
  Cloudflare-proxied (orange-cloud) or Tunnel hostname resolves to a Cloudflare
  IP, so it cannot be the origin: `ORIGIN_HOST` must be a DNS-only name that
  reaches the listener directly. The Worker is a relay, not a NAT-punching
  tunnel; a private origin needs a non-Cloudflare TCP forwarder or a Workers
  VPC binding. The origin must also accept the Worker's plaintext or public-CA
  TLS connection; Replicord's mutual-TLS listener cannot authenticate a Worker.
  The WebSocket layer rejects fragmented messages and text frames instead of
  reassembling them. Compression (permessage-deflate) is not implemented.
- **No QUIC, Iroh, or libp2p transport.** The `MessageStream` boundary admits
  them, but adding an async runtime and hole punching is not part of this
  build.
- **Snapshot bytes are trusted input.** `Snapshot::decode` verifies the format,
  digest, limits, and self-identity base vector, not authenticity. A crafted
  snapshot can choose values and provenance; only import one from a source you
  trust. Baseline stamps are not garbage-collected after a logged winner
  supersedes them; their count is bounded by the imported snapshot.
- **No certificate rotation or revocation list.** A peer is revoked by removing
  its certificate from the pinned set; established sessions continue until
  closed.
- **At-rest encryption is planned but not yet implemented.** TLS 1.3 with
  pinned identities protects data in transit; the SQLite file itself is plain.
  Place the database on an encrypted filesystem or volume if that is required.
  Encryption of the operation log remains on the roadmap and must use an
  established crate, not a hand-written crypto layer.
- **Restoring a database from backup can reuse counters.** Opening a restored
  database detects a clock/log regression and fails with a typed
  `CounterRegression` error rather than silently reusing counters. Recovery is
  explicit: restore all replicas to the same point, or call
  `reset_replication_metadata` and resynchronize. See `docs/recovery.md`.
- **Wall-clock time is never used for ordering.** Lamport values are stored,
  advanced by capture and apply, and used only as a deterministic LWW
  tie-breaker. A write made after observing another write always has a greater
  Lamport value, but concurrent writes are ordered arbitrarily and
  deterministically.
