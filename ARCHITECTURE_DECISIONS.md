# Architecture decisions

Each decision states the alternatives, evidence, and consequences. Code-level
details are in `docs/architecture.md`; distributed semantics in
`DISTRIBUTED_SYSTEMS_DESIGN.md`.

## ADR-01 — Build a crate rather than adopt CR-SQLite, Loro, or Automerge

- Context: the target is arbitrary SQLite schemas with application-defined merge
  rules and no central service.
- Alternatives: CR-SQLite (SQL rows, CRR restrictions, LWW-centric); Loro and
  Automerge (document CRDTs with their own operation logs).
- Decision: implement a replication layer around ordinary SQLite tables.
- Evidence: `research.md` §12, with source references. CR-SQLite has a per-table
  clock keyed by row/column; Loro/Automerge use a document model.
- Consequence: we own the protocol, migrations, and compatibility burden.

## ADR-02 — Capture in the business transaction with SQLite triggers

- Alternatives: SQLite session extension (changesets), application outbox,
  polling.
- Decision: `AFTER INSERT/UPDATE/DELETE` triggers write operation rows in the
  same transaction. Echo suppression uses a connection-scoped user function
  because triggers cannot read TEMP tables.
- Consequence: writes must use a Replicord-managed connection; foreign
  connections fail loudly. Trigger overhead is measured and documented.
- Rejected: session extension (opaque changesets, conflict semantics), polling
  (missed intermediate states, latency).

## ADR-03 — Operation identity is `(origin peer, per-origin counter)`

- Alternatives: UUIDs, hash-addressed changes, Lamport-only ids.
- Decision: dense per-origin counters. The applied log is contiguous, so a
  version vector is an exact summary and missing operations are detectable.
- Consequence: counters must never regress; restore-from-backup is detected.
  A cloned identity can reuse counters; documented.

## ADR-04 — Dependencies are exact, not probabilistic

- Alternatives: Automerge-style Bloom filters over change hashes; interval
  summaries.
- Decision: each operation carries the version vector it observed, stored
  row-wise in `_replicord_op_deps`.
- Consequence: exact missing-dependency detection and simple convergence, at the
  cost of one row per known origin per operation. Compact encoding is a planned
  format change.

## ADR-05 — Lamport is stored, not derived

- History: originally `1 + sum(applied)`. That lets a local write immediately
  after applying a remote write receive the same Lamport value, so the older
  operation can win the tie-break.
- Decision: store the counter in `_replicord_state`; capture increments it,
  apply raises it to at least the highest applied value. Metadata v3.
- Consequence: one hot-row update per capture, about 15% in some runs. The
  causality guarantee is worth it.

## ADR-06 — Report-only by default; LWW and custom are opt-in

- Alternatives: LWW everywhere (simpler convergence, silent value loss).
- Decision: keep local data and record a conflict unless the application opts
  into a merge rule.
- Consequence: policy is part of the schema fingerprint. Report-only is not a
  convergent merge for conflicting writes; the docs say so.

## ADR-07 — Blocking, runtime-free core

- Alternatives: async core, tokio, QUIC/Iroh.
- Decision: blocking `MessageStream` + `ReplicaStore`; no I/O in the core.
- Evidence: SQLite is synchronous; the sync loop is request/response; a runtime
  would enlarge the dependency and MSRV surface.
- Consequence: adapters can run on any runtime. No async cancellation semantics;
  a session must be run on a dedicated thread.

## ADR-08 — Bounded everything at the trust boundary

- Decision: frame, operation count, dependency count, summary size, row/value,
  pending count and bytes, remembered peers, and conflict pages are bounded.
- Consequence: some legitimate extreme workloads are rejected with typed errors;
  callers can page or batch. No unbounded queue is reachable from a peer.

## ADR-09 — Peer-aware pruning, explicit only

- Decision: prune only below the minimum acknowledged prefix of known peers,
  retain a window and LWW winners, and never run automatically.
- Consequence: forgotten peers and new peers are not covered; onboarding needs
  history or a seed. A snapshot format is the next design item.

## ADR-10 — Transport security is explicit, not implicit

- Decision: plain transports are unauthenticated; mutual TLS pins certificates
  and provides identity; public-CA TLS proves the host only; WebSocket adds an
  optional bearer token.
- Consequence: the application chooses the trust boundary. The protocol peer id
  is not a proof on unauthenticated or public-CA paths.

## ADR-11 — Metadata migrations are forward-only and transactional

- Decision: versioned metadata, v1→v2→v3→v4→v5 chain, newer versions rejected.
- Consequence: no downgrade. An old binary cannot open a newer database; this is
  deliberate and tested.
