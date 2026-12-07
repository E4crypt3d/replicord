# Distributed systems design

Status: describes the implementation as of 2026-12-08 and separates guarantees
from non-guarantees. Source claims about other projects were checked in the
vendored sources listed at the end.

## Model

Each replica is an independent SQLite database with:

- a stable peer identity (`PeerId`, 32 bytes),
- a per-origin contiguous operation counter,
- an operation log containing the operations it has applied or captured,
- a version vector (`origin -> highest contiguous applied counter`) that exactly
  summarizes the log prefix,
- a bounded pending buffer for operations whose dependencies are missing.

An operation is `(origin, counter)` plus the version vector its author had
applied, a Lamport value, the table, primary key, and one of insert, update, or
delete. Inserts and deletes carry the full row; updates carry one column with
before and after values.

Causality comes only from the dependency vector. Wall-clock time is never read
for ordering. The Lamport value is a deterministic LWW tie-breaker and is
advanced by capture and apply, so a write made after observing another write
has a greater value.

## Session protocol

```text
Initiator                         Responder
Hello(version, id, schema, vv) ->
                                  HelloAck(version, id, schema, vv)
                                  (both record the claimed peer summary,
                                   capped by local history)
<-- Ops(batch), ... --            pull: responder sends what initiator lacks
Ack(vv) after durable apply -->
Done -->
                                  push: initiator sends what responder lacks
Ops(batch) ... -->
<-- Ack(vv)
Done
```

- A batch is bounded by operation count and by an estimated frame budget; the
  store also stops reading at that byte budget.
- The receiver acknowledges **after** its apply transaction commits.
- Any error is sent as `Abort(code, detail)` so both sides fail with the same
  typed reason.
- The driver requires a reliable, ordered byte stream per session. It does not
  resume a half-written frame. Losing a connection loses the session, not the
  data: the next session recomputes what is missing from the version vectors.
- Duplicate operations are ignored after validation. Applying is at-least-once
  with idempotent effects; **there is no exactly-once delivery claim**.

## Delivery and ordering assumptions

| Fault | Behavior |
|---|---|
| Duplicate operation | ignored by `(origin, counter)`; counted as duplicate |
| Operation arrives before its dependency | parked; applied when the dependency arrives |
| Operation arrives after its dependency | applied immediately |
| Reordered batches inside one session | not supported; the transport must preserve order |
| Reordered sessions | safe; each session re-derives the missing set |
| Connection drops before ack | receiver's commit is durable; sender resends; dedupe applies |
| Connection drops mid-frame | transport error; session aborts; no partial apply |
| Peer offline for months | next session sends the missing prefix, subject to pruning |
| Two peers connect simultaneously | safe; each session is independent. Concurrent writes on one `Replica` connection are not supported. |
| Stale peer metadata | progress is capped by local history; pruning uses the minimum known prefix |

## Convergence

- **Report-only** (default): a conflicting write is recorded and local data is
  kept. This is deterministic per replica but it is **not** a convergent merge:
  concurrent conflicting updates can leave replicas with different values.
- **LWW**: total order `(lamport, origin, counter)`. Deterministic, order
  independent, and convergent for concurrent inserts, deletes, updates, and
  re-inserts. A concurrent delete beats an update; a later insert can resurrect.
- **Custom**: a named resolver must be deterministic. A non-deterministic
  resolver breaks convergence; this is the caller's contract, not something the
  library can enforce.
- Policies and table shapes are part of the replicated-schema fingerprint. A
  mismatch aborts before data is read.

## Garbage collection safety condition

Let:

- `C[o]` be the local applied prefix for origin `o`.
- `A[i][o]` be the last acknowledged prefix reported by known peer `i`.
- `R` be the retention window.

Pruning may delete operations of origin `o` at or below

```text
T[o] = min(C[o], min_i A[i][o], max(0, C[o] - R))
```

except that the newest operation per origin and the presence/column winners for
resolved-policy tables are retained.

Safety argument: every **known** peer has applied every operation at or below
`T[o]`, so deleting those operations cannot prevent a known peer from satisfying
a future dependency or from applying a later operation. The invariant does not
cover a peer that has never synchronized: it is absent from `_replicord_peers`
and cannot lower the minimum. Bootstrapping such a peer requires retained history
or a database seed/snapshot. This limitation is recorded in
`FAILURE_RECOVERY_MATRIX.md` and `docs/recovery.md`.

## Membership and identity

- Identity is a 32-byte value configured at open and pinned in the database.
  Reopening with a different identity fails.
- With mutual TLS, the handshake peer id must equal the certificate hash.
  With public-CA TLS or plain transports, the peer id is an assertion.
- There is no automatic discovery, join protocol, or leader election. A session
  needs an address supplied by the application.
- A cloned disk image shares a peer identity and therefore shares counters.
  Counters can collide; the clone must be treated as the same replica or given a
  new identity and a fresh database.

## Comparison with mature local-first systems

| Project | Sync model | Relevant difference |
|---|---|---|
| **Automerge 0.12** | Per-peer sync state, heads plus Bloom filters of change hashes, reliable in-order stream (`src/sync.rs:1-20,136-191,310-354`) | Replicord uses exact version vectors and a two-phase pull/push, not Bloom filters. Automerge's Bloom approach reduces metadata for hash-addressed histories; Replicord's vectors are exact and cheap because operation ids are dense counters. |
| **Loro 1.20** | Op log with pending-byte accounting and internal compaction/snapshot storage (`loro-internal-1.20.0/src/oplog/pending_changes.rs:24-81`, `change_store.rs:342-3702`) | Replicord borrowed the pending byte budget. Loro compacts internal storage and imports snapshots; Replicord has no snapshot/bootstrap format yet. |
| **CR-SQLite** | Per-table clock table keyed by `(row key, column)` with a `db_version` index (`core/rs/core/src/bootstrap.rs:204-223`); LWW-style column CRDTs, counters unsupported | Replicord keeps one append-only log and adds a winner index only for resolved policies. Both avoid a central server. Replicord supports arbitrary primary keys and custom resolvers; CR-SQLite exposes a narrower CRR contract. |
| **Iroh 1.6** | QUIC transport with relay/discovery/ALPN configuration (`src/endpoint.rs:517-591`) | Not adopted. It solves discovery and hole punching, not replication semantics. The `MessageStream` boundary admits an adapter; adding async/QUIC is a future transport, not a core change. |
| **Ditto** | Proprietary peer-to-peer data sync | No source or protocol specification was available. Marketing claims were not treated as evidence and no design was copied. |

## Deliberate non-goals

- Byzantine fault tolerance. A peer that has passed authentication is trusted
  to follow the protocol; a lying peer can refuse to apply or drop data.
- Exactly-once delivery. The guarantee is idempotent apply under retry.
- Multi-writer access to one SQLite connection.
- Automatic schema migration between incompatible versions.
- At-rest encryption.
- Central relay operation.

## Open design work

1. A snapshot/bootstrap format so a new peer can join after pruning without a
   full log or a database copy.
2. Compact dependency encoding (one blob per operation) to remove O(origins)
   dependency rows.
3. Optional Merkle/interval summaries for very large histories; not justified
   before measurements show the version vector dominates.
4. A formal model (TLA+ or PlusCal) of the session and apply state machine,
   checked against the executable tests.
