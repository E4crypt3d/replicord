# Limitations

These are deliberate boundaries of the current implementation, not to-do notes.
Each one names what happens and what the application must do instead.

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
5. **Schema changes require re-registration.** Registering a table stores a
   shape fingerprint. Opening a database whose registered tables changed fails
   with a typed `SchemaDrift` error; alter the schema through a deliberate
   migration and register again. Peers with different replicated schemas
   refuse to synchronize.

## Supported schema shapes

- Ordinary tables (rowid or `WITHOUT ROWID`) with a single or composite primary
  key whose columns are `NOT NULL` (an `INTEGER PRIMARY KEY` is exempt because
  SQLite never makes it null).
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

## Operations

- **One replica connection, one sync session at a time.** `Replica` is `Send`
  but not a thread-safe shared handle; use one connection per thread or guard it
  with a mutex. Apply refuses to start inside an application transaction.
- **Pending is bounded** (`max_pending_ops`, 100,000 by default). Reaching the
  bound aborts the apply transaction with a typed resource-limit error instead
  of growing without limit.
- **A peer missing a third-party dependency stalls the phase.** The operations
  stay pending and are applied after a session with a replica that holds the
  missing dependency. This is reported as `SyncReport::stalled`; no progress is
  claimed and nothing is dropped.
- **History is not garbage-collected yet.** The operation log grows with every
  change. A retention/GC policy is required before long-lived deployments.
- **The default build has no transport.** Enable the optional `tls` feature for
  TCP with mutual TLS and pinned certificates, or supply your own
  `MessageStream`. If you supply one, `MessageStream` is the trust boundary:
  either authenticate it and implement `authenticated_peer`, or terminate TLS
  in front of it. The protocol's peer id alone is an assertion, not a proof.
- **No certificate rotation or revocation list.** A peer is revoked by removing
  its certificate from the pinned set; established sessions continue until
  closed.
- **No at-rest encryption.**
- **Restoring a database from backup can reuse counters.** Counter regression
  detection and controlled resynchronization are not implemented yet; restore
  all replicas from the same point or start a new peer identity.
- **Wall-clock time is never used for ordering.** Lamport values are derived from
  the applied-operation count and are only a deterministic tie-breaker.
