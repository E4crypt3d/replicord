# Architecture

## Pieces

| Crate | Responsibility |
|---|---|
| `replicord-core` | Values, operation model, version vectors, wire messages, sync state machine. No I/O, no SQLite. |
| `replicord-sqlite` | Metadata schema, transactional capture, operation log, pending buffer, apply engine. |
| `replicord-transport` | Length-delimited framing over any blocking byte stream, plus TCP, Unix-socket, stdio, mutual-TLS, and WebSocket carriers. |
| `replicord-testing` | In-memory duplex, failure injection, test helpers. |
| `replicord` | Facade and re-exports. |

The sync driver takes two traits: `ReplicaStore` (storage, implemented by the
SQLite layer) and `MessageStream` (bytes). Everything the driver needs is
expressed through them, so the engine can run over a socket, a WebSocket
bridge, an in-process pipe, or a test double.

## Capture

Each registered table gets `AFTER INSERT`, `AFTER DELETE`, and per-column
`AFTER UPDATE ... WHEN OLD.c IS NOT NEW.c` triggers plus one trigger for a
primary-key change (recorded as delete plus insert). Trigger bodies append
operation rows to the replication tables **inside the application's
transaction**. A rollback removes the business change and its log rows
together.

Triggers are main-schema objects and therefore cannot read a temporary guard
table. Echo suppression uses a connection-scoped SQL function,
`replicord_capture_enabled()`, registered by the Replicord connection. The apply
path sets the flag to false for its transaction, so its own writes do not
re-enter the log. A connection that did not register the function fails loudly
when it writes a replicated table instead of silently skipping capture.

## Operation identity and causality

An operation is identified by `(origin, counter)`; the counter is allocated
inside the writing transaction from the local row of `_replicord_clock`. The
applied log is contiguous per origin, so a version vector (origin -> highest
applied counter) is an exact summary: there are no hidden holes.

Each operation also stores the clock it observed as dependencies, either as
row-wise entries in `_replicord_op_deps` (capture) or from the wire (apply).
An operation is applied only when every dependency is satisfied, otherwise it
is parked in `_replicord_pending`, keyed by its identity so duplicates collapse.

Lamport time is stored in `_replicord_state`. Capture increments it with each
operation in the same trigger; apply raises it to at least the highest applied
operation's Lamport value. A local write made after observing a remote operation
therefore always receives a greater timestamp, and the value remains strictly
increasing in causal order. It is reserved for deterministic last-writer-wins
tie-breaks; causality always comes from the dependency vector.

## Conflict resolution

Each table stores a `TablePolicy`: a default policy plus optional per-column
overrides. The shape of the table and the policy are both part of the schema
fingerprint, so replicas with different merge rules refuse to synchronize.

- **Report only** (default) compares the operation's before-value with the local
  value. A mismatch keeps local data and writes a conflict record.
- **Last writer wins** compares total order stamps `(lamport, origin, counter)`
  against the latest operation in the log for that row (presence) or column.
  The winner is applied, the loser is logged as superseded. Because the stamp
  is intrinsic to the operation, the result does not depend on arrival order.
- **Custom** calls a named, registered resolver with both values and the remote
  operation's metadata. The resolver returns keep-local, take-remote, or a
  replacement value. A non-deterministic resolver breaks convergence; this is
  documented rather than hidden.

The winner queries read the operation log rather than a separate version table,
so local writes participate without any extra capture work.

## Sync session

Two peers run one two-phase exchange:

1. `Hello`/`HelloAck` carry the protocol version, peer id, replicated-schema
   fingerprint, and the sender's version vector.
2. The initiator pulls: the responder sends `Ops` batches, the initiator applies
   and answers each batch with `Ack(version vector)` after the transaction
   commits. `Done` ends the phase.
3. The initiator pushes: the same exchange with the roles reversed.
4. Any error is reported to the peer as an `Abort` frame with a typed code, so
   both sides fail with the same reason instead of waiting.

A sender caps a batch by operation count and by the configured frame budget
before encoding it. The store is given the same byte budget while reading the
log, so an export cannot materialize an unbounded batch of large values. A
batch that would make no progress (the peer is blocked on a third-party
dependency) ends the phase without looping, and is reported as `stalled`.

## Storage layout

| Table | Contents |
|---|---|
| `_replicord_state` | Single row: peer id, metadata schema version, protocol version, Lamport counter. |
| `_replicord_clock` | Applied contiguous prefix per origin. |
| `_replicord_ops` | Append-only operation log, unique `(origin, counter)`, local insertion order. |
| `_replicord_op_deps` | Normalized dependency vectors per operation. |
| `_replicord_pending` | Operations waiting for a missing dependency, bounded. |
| `_replicord_conflicts` | Persisted reasons for operations that were not applied. |
| `_replicord_tables` | Registered tables: replicated columns, primary key, shape fingerprint. |
| `_replicord_peers` | Last acknowledged version vector reported by each peer. |
| `_replicord_gc` | Per-origin highest counter removed by pruning, so a peer behind it gets `HistoryPruned`. |
| `_replicord_baseline` | Snapshot id, source, base vector, and Lamport for an imported snapshot. |
| `_replicord_baseline_presence` | Presence stamp for each row imported from a snapshot. |
| `_replicord_baseline_column` | Per-column winning stamp for each row imported from a snapshot. |

The metadata schema version is checked on open. A database written by a newer
build is rejected; migrations are forward-only and transactional.

## Failure behavior

- A failed trigger statement rolls back the business statement: the application
  never sees a write whose log entry was lost.
- Apply runs in one `BEGIN IMMEDIATE` transaction; the process crashing before
  commit leaves no partial state.
- SQL for each registered table is built once at registration and prepared
  statements are cached; the write and apply paths do not format SQL or clone
  text and blob parameters per operation.
- The receiver acknowledges only after commit. A crash in between causes the
  sender to retransmit, and the receiver's identity-based dedupe makes the
  retransmission a no-op.
- Conflicting operations are logged and reported; local data is not overwritten.
