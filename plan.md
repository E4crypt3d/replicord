# Replicord — Implementation Plan

Companion to `research.md` (evidence and build-vs-adopt decision) and `todo.md` (executable checkboxes). Governed by `AGENTS.md`.

## 0. Goal and scope

**Goal:** an embeddable, permissively licensed Rust crate that turns independent SQLite databases into offline-first, bidirectionally replicating peers, with deterministic convergence, configurable conflict resolution, and no central service.

**Everything that makes the crate better is in scope.** Scope is managed by evidence and priorities, not by a fixed exclusion list. The current focus is reliability, safety, deterministic convergence, broad platform coverage and an extensible policy API. Additional transports, CRDT column types and deeper compatibility work are planned improvements, documented in `todo.md` and `docs/limitations.md`, not permanent prohibitions. Each addition must be opt-in where it changes behavior, versioned where it changes the wire format or stored metadata, and backed by tests and documentation.

**Example integration (one consumer only):** the user's tailoring application currently syncs through a Cloudflare Worker + D1 using a durable outbox and per-branch cursors. Replicord should make it possible to remove D1 from the sync path while keeping that app's conflict rules (see `research.md` §11). No tailoring table, field, or business rule belongs in the core crate; those rules are expressed through generic policies and custom resolvers. Reliability for arbitrary SQLite schemas is the release criterion, not convenience for this one app. Cloud backup/notification services may remain optional and separate.

## 1. Core invariants (must hold in every phase)

1. Business row changes and replication-log rows are committed in the **same SQLite transaction**.
2. Operation id = `(origin_peer_id, per_origin_counter)`; monotonically increasing locally; globally unique; stable across restarts.
3. Applying an operation is idempotent; duplicates are ignored after validation.
4. Sync cursors advance only after the receiver's commit is durable.
5. No wall-clock time is used for causal ordering; Lamport value is only an LWW tie-breaker.
6. No change is silently discarded; unresolved conflicts are persisted and reported.
7. Transport is a trait; the core performs no network I/O.
8. Stored metadata and wire protocol are versioned; incompatibility is a typed error, not corruption.

## 2. Repository layout

```
replicord/
├── AGENTS.md, README.md, LICENSE (MIT), CHANGELOG.md
├── research.md, plan.md, todo.md
├── Cargo.toml                      # workspace
├── crates/
│   ├── replicord/                  # facade + builder API
│   ├── replicord-core/             # op model, causal metadata, policies, protocol state machine (pure)
│   ├── replicord-sqlite/           # schema, migrations, triggers, op log, apply engine
│   ├── replicord-transport/        # Transport trait, TCP+rustls; features: quinn, iroh, libp2p
│   └── replicord-testing/          # harness, fault injection, proptest generators
├── examples/{two-peers,offline-reconnection,custom-conflict-resolution,outbox-migration}/
├── benches/                        # criterion; no published numbers until measured
├── tests/                          # cross-crate integration, old↔new compatibility
└── docs/{architecture,protocol,conflicts,security,recovery,limitations,performance}.md
```

`replicord-crypto` / `replicord-protocol` are intentionally **not** separate crates initially (see `research.md` §6).

## 3. Technical design decisions (locked for Phase 2; revisit with evidence)

| Area | Decision |
|---|---|
| SQLite access | `rusqlite 0.43.0` (MIT, MSRV 1.89) with `bundled`, `wal`, `session`, `preupdate_hook` features; MSRV target 1.89 for core/sqlite, 1.91 only for optional iroh |
| Change capture | `AFTER INSERT/UPDATE/DELETE` triggers per registered table, guarded by a connection-scoped UDF, writing per-column op rows into `_replicord_ops` inside the app transaction; preupdate hook as optimization only |
| Echo suppression | Main-schema triggers use `WHEN replicord_capture_enabled()`; apply path flips the in-memory flag for its connection inside the apply transaction. Writes to registered tables must use the Replicord-managed connection. |
| Causal metadata | Dotted version vectors: op id `(peer, counter)` + dependency vector; Lamport only for LWW tie-break; causal length for tombstones |
| Missing-change detection | Per-peer contiguous applied prefix + hole set, exchanged as version-vector/interval summaries; optional bloom-style "have" filter later |
| Serialization | `serde` + `postcard` inside an explicit versioned envelope (magic, protocol version, capabilities, message type) |
| Default transport | TCP + `rustls 0.23.x` with mTLS using pinned self-signed Ed25519 certificates and ALPN `replicord/1`; peer id comes from the verified certificate |
| Optional transports | `quinn` (QUIC), `iroh` (dial-by-key, optional relays), `libp2p` — all feature-gated behind `Transport` |
| Conflict policies | `Lww`, `PerColumnLww`, `Counter`, `SetAdd`, `AppendOnly`, `Tombstone`, `Custom`, `ReportOnly`; per table and per column; no implicit LWW |
| GC | Peer-aware: prune only below minimum ACKed prefix of known peers with retention window; explicit peer-removal and full-resync command |
| Testing | tokio test harness with in-memory/TCP transports, proptest shuffled-delivery convergence, fault injection for crashes/network partitions, criterion benchmarks |

### 3.1 Capture and echo suppression

A remote apply writes to user tables, so the same triggers would fire and create a second, local operation. Suppress it with a connection-scoped SQL function registered on each Replicord-managed connection:

- Triggers are main-schema objects with `WHEN replicord_capture_enabled()`, so they fire only for connections that registered the function.
- The apply path sets the in-memory flag false inside the apply transaction, then restores it after commit or rollback. The flag is never persisted; a crash resets it.
- Writes to registered tables through other connections or external tools are unsupported and will fail with "no such function"; document this explicitly.
- Use `AFTER UPDATE` with `WHEN OLD.col IS NOT NEW.col` per column rather than `UPDATE OF col`, because the latter fires on SET-clause membership, not value change.
- Primary-key changes are captured as a delete/insert pair. Generated columns cannot be assigned and are excluded from per-column capture.
- A connection-local `_replicord_txn_id()` function supplies the group id for multi-table transactions.

## 4. Data model sketch (Phase 2)

```sql
CREATE TABLE _replicord_meta (
  key TEXT PRIMARY KEY, value BLOB NOT NULL
); -- schema_version, protocol_version, node_id, local_counter, schema_fingerprint

CREATE TABLE _replicord_ops (
  origin_id BLOB NOT NULL, counter INTEGER NOT NULL,
  deps BLOB NOT NULL, lamport INTEGER NOT NULL,
  table_name TEXT NOT NULL, pk BLOB NOT NULL, column_name TEXT NOT NULL,
  before_val BLOB, after_val BLOB, causal_len INTEGER NOT NULL,
  txn_id BLOB NOT NULL, seq INTEGER NOT NULL,
  PRIMARY KEY (origin_id, counter)
);
CREATE INDEX _replicord_ops_table_pk ON _replicord_ops(table_name, pk, counter);
CREATE INDEX _replicord_ops_txn ON _replicord_ops(txn_id);

CREATE TABLE _replicord_peers (
  peer_id BLOB PRIMARY KEY, contiguous INTEGER NOT NULL,
  holes BLOB NOT NULL, last_seen INTEGER, capabilities INTEGER NOT NULL,
  authorized INTEGER NOT NULL
);

CREATE TABLE _replicord_pending (
  origin_id BLOB NOT NULL, counter INTEGER NOT NULL, op BLOB NOT NULL,
  PRIMARY KEY (origin_id, counter)
);

CREATE TABLE _replicord_conflicts (
  id INTEGER PRIMARY KEY, op_id BLOB NOT NULL, table_name TEXT NOT NULL,
  pk BLOB NOT NULL, column_name TEXT, detail TEXT NOT NULL,
  resolved INTEGER NOT NULL DEFAULT 0
);
```

Fields are illustrative; finalize after the Phase 2 failing tests exist. All writes to these tables and to user tables are in one transaction.

## 5. Wire protocol sketch (Phase 4)

1. TLS 1.3 mutual authentication completes first; peer identity is the Ed25519 public key in the verified client certificate (self-signed, pinned by the local allowlist). No custom signature protocol is required.
2. `Hello { magic, protocol_version, capabilities, nonce, schema_fingerprint }`.
3. `HelloAck { selected_version, capabilities, schema_fingerprint, nonce_ack }`.
4. `Summary { per_origin: [(origin, contiguous_prefix, holes_or_bloom)] }`.
5. `Ops { batch: Vec<Operation>, compressed: bool }` — bounded by bytes/count.
6. `Ack { applied_up_to: Vec<(origin, counter)>, rejected: Vec<(op_id, reason)> }`.
7. `Bye` / error frames with typed codes (`IncompatibleVersion`, `Unauthorized`, `SchemaMismatch`, `InvalidOp`, `ResourceLimit`).

Every received frame is size-limited and fully validated before any transaction begins. Peer identity comes from the verified TLS client certificate; TLS provides channel encryption and mutual authentication.

## 6. Phase gates and definition of done

### Phase 2 — Minimal working replication
- DoD: two peers exchange incremental ops over a test transport; duplicate/out-of-order delivery tests pass; reconnection catch-up works; rollback leaves no log rows; crash simulation between "row write" and "ACK" does not advance cursor.
- Tests: two-peer sync, three-peer sync, rollback, reconnection, duplicate/out-of-order, large batch.

### Phase 3 — Conflict resolution
- DoD: per-table/per-column policies implemented; concurrent same-column, different-column, update-vs-delete tests pass; report-only conflicts are persisted; deterministic convergence under all delivery orders.
- Tests: property-based convergence with shuffled messages, custom resolver determinism, tombstone/reinsert.

### Phase 4 — Networking and security
- DoD: TCP+rustls transport passes mutual-auth tests; unauthorized peers rejected; malformed/oversize frames rejected; negotiation failure produces typed errors; Iroh feature compiles and passes smoke test.
- Tests: unauthorized connection, replay, schema mismatch, protocol mismatch, fuzzed frame parsing (targeted proptest).

### Phase 5 — Production hardening
- DoD: crash/power-loss fault injection, backup restoration, GC safety with long-offline peers, schema migration tests, criterion benchmarks with recorded methodology, `cargo deny`/`semver-checks` in CI.
- Tests: crash during sync, restoration, history-pruning safety, long-offline catch-up, benchmark baseline committed.

### Phase 6 — Public release
- DoD: README, install/quick start, architecture/protocol/conflict/security/recovery/limitations docs, three examples, LICENSE, CI green on stable+MSRV, CHANGELOG and release checklist.

## 7. Decision log (append-only)

| Date | Decision | Alternatives | Reason |
|---|---|---|---|
| 2026-12-07 | Build a new crate rather than adopt CR-SQLite/Ditto/Loro/Automerge | adopt/extend each | Schema restrictions, custom resolvers, closed source, or data-model mismatch — see `research.md` §1–2 |
| 2026-12-07 | Triggers for durable capture, session extension optional | session-only, update hook only | Atomicity with business transaction; hook is connection-local/post-commit risk |
| 2026-12-07 | Dotted version vectors + Lamport tie-break | timestamps, pure Lamport, pure VV | Causality, missing-op detection, no clock assumption |
| 2026-12-07 | `postcard` + versioned envelope | bincode 3, JSON, protobuf | Compact, serde-based, actively maintained; explicit versioning |
| 2026-12-07 | 5 crates, not 6 | proposed 6-crate split | Avoid premature fragmentation of crypto/protocol modules |
| 2026-12-07 | MIT-only license | MIT OR Apache-2.0 | User decision: open-source MIT crate; dual-licensed dependencies used under their MIT option |
| 2026-12-07 | Revision pass: keep SQL + custom resolvers; borrow CR-SQLite/Loro/Automerge ideas rather than adopting a CRDT data model | adopt CRDT model as the core | Deep source study: CR-SQLite CRR constraints and LWW default; Loro's own "when not to rely on CRDTs"; Automerge needs reliable in-order streams |
| 2026-12-07 | mTLS with pinned self-signed Ed25519 certificates via rustls + rcgen; no custom signature protocol | custom signed handshake, raw TCP | Source-verified ED25519 support and mandatory client-cert verification in rustls 0.23.48; verify rcgen Ed25519 signing by test in Phase 4 |
| 2026-12-07 | Echo suppression via connection-scoped UDF guard in main-schema triggers | TEMP guard table, dedupe-only | SQLite docs: non-TEMP triggers cannot read other schemas; TEMP triggers fire only for the defining connection |
| 2026-12-07 | Writes to registered tables must go through Replicord-managed connections | arbitrary external writers | UDF guard must exist on the writing connection; record as a documented limitation |
| 2026-12-07 | Source-level study before final decisions | docs-only comparison | Observed CR-SQLite's sync-bit triggers, Loro's dependency-keyed pending queue, Automerge's deadlock/reset logic, rusqlite session scoping, Iroh's legacy ALPN support (`research.md` §10) |
| 2026-12-07 | Support the tailoring app as an example without baking its schema into core | tailoring-specific crate | Its existing outbox/cursor/conflict rules map to generic policies; D1 must be removable from the sync path (`research.md` §11) |
| 2026-12-07 | Blocking `MessageStream` trait; no async in core or storage | async traits / tokio core | SQLite is synchronous; network transports adapt with channels. Keeps the dependency graph small (no runtime) and the state machine testable. |
| 2026-12-07 | Applied log is contiguous per origin; summaries are version vectors with no holes | advertised hole sets | A hole can never be applied, so the log itself stays contiguous. Unapplied operations live only in the bounded pending table and are not advertised. |
| 2026-12-07 | Dependencies stored row-wise in `_replicord_op_deps` | per-op dependency BLOB | Triggers can append rows inside the business transaction without a re-entrant UDF that reads other tables; the blob encoding would require one. |
| 2026-12-08 | Lamport stored in `_replicord_state`, advanced by capture and apply | derive it as `1 + total applied` | A later local write can tie with an operation it just observed when derived from the applied count; a stored counter updated to at least the observed maximum makes causally later writes strictly greater. |
| 2026-12-07 | No savepoints around single-row apply statements | savepoint per operation | SQLite rolls back a failed statement atomically, and the default conflict resolution is ABORT. Savepoints remain only for the delete+insert row replacement, which must be all-or-nothing. |
| 2026-12-07 | Persist the applied clock once per apply transaction | update per operation | Intermediate prefix values exist only in memory during the transaction; durability needs the final value. |
| 2026-12-07 | LWW winner read from the operation log, including superseded ops | separate per-column version table | The log is the authoritative history; local writes already participate without extra capture statements. Index `(table, pk, lamport, origin, counter)` supports it. |
| 2026-12-07 | Policies are part of the schema fingerprint | local-only policy | Two replicas applying different merge rules silently diverge; refusing to sync is the safe failure. |
| 2026-12-07 | TLS transport feature-gated, ring provider, pinned self-signed Ed25519 certs | default-on TLS with aws-lc-rs | Keeps the default build dependency-free; ring avoids a C toolchain. Peer identity is SHA-256 of the verified certificate and is bound to the protocol handshake. |
| 2026-12-07 | Transport identity hook on `MessageStream` | peer id from handshake only | Prevents a peer from claiming an identity its certificate does not prove. |

## 8. Version support matrix (latest *and* recent)

| Axis | Supported | CI / verification |
|---|---|---|
| Rust | current stable (1.100.1 observed 2026-12-07), previous two stables where MSRVs allow, MSRV 1.89 core/sqlite, 1.91 with iroh | `cargo +stable test`, `cargo +1.99 test`, `cargo +1.98 test` where feasible, `cargo +1.89 test -p replicord-core -p replicord-sqlite`; record toolchain versions from `rustc --version` in CI log |
| SQLite | bundled engine from `libsqlite3-sys 0.40.0` (3.54.1), system SQLite ≥3.45.3, upstream latest 3.55.0 when available; ≥3.54.0 for session apply | test bundled and system configurations; assert `sqlite3_libversion()` at runtime and skip/gate session tests below 3.54.0 |
| Wire protocol | current version + previous version negotiated | old-peer↔new-peer integration test using a fixture built from the previous crate version |
| Stored metadata | current schema version + forward migration from previous | upgrade test from a fixture database written by the previous version; downgrade must fail with a typed error |
| Dependencies | semver-compatible ranges; no exact newest-only pins | periodic `cargo update` job running full test suite |

## 9. Code quality bar

No placeholders (`todo!`, `unimplemented!`, stubs) in claimed-complete code. No unnecessary comments; comment only non-obvious *why*. Never put todo numbers, checklist references, issue IDs, or completion notes in source code — progress is tracked only in `todo.md`. Typed errors, no `unwrap`/`expect` on peer-controlled input, no `panic` from library code. Explicit edge-case handling and tests for empty/oversized frames, duplicates, holes, replay, interrupted transactions, restore-from-backup, and version mismatch. `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` must pass.

## 10. Design decisions

Resolved 2026-12-07 (`research.md` §8): MIT-only license; MSRV 1.89 for core/sqlite, 1.91 only with iroh; desktop, server and mobile targets with no platform-specific core code (WASM unverified); the tailoring application is one example consumer and not a design input; TLS in transit with no at-rest encryption in v1.

CRDT scope follows the library survey in `research.md` §12: keep the SQL row model with report-only conflicts by default, opt-in scalar LWW, custom resolvers, append-only and tombstone policies. Do not add first-class counter, set, text, list or fractional-index column types to v1. Robustness and flexibility are both release criteria: every policy must converge deterministically, surface typed conflicts, bound memory and remain crash-safe, while the versioned policy registry and protocol allow new merge behavior to be added later as opt-in, versioned extensions.

## 11. Implementation status (2026-12-08)

Implemented and covered by tests:

- Transactional trigger capture with connection-scoped echo suppression,
  including PK changes, per-column updates, generated columns, WITHOUT ROWID,
  composite keys, and multi-row statements.
- Contiguous operation log, normalized dependencies, bounded pending buffer,
  idempotent apply, `BEGIN IMMEDIATE`, durable acknowledgements, stall
  detection, session bounds, and typed aborts.
- Report-only, per-column LWW, and named custom resolvers; policy is part of
  the replicated-schema fingerprint. Metadata v1 -> v2 -> v3 migration, including the stored Lamport counter.
- TCP, Unix-socket, stdio, and generic `Read + Write` carriers with timeouts
  and frame limits; optional TCP + mutual TLS with pinned self-signed Ed25519
  certificates; optional WebSocket client/server (including `wss`) with
  subprotocol negotiation and bearer authorization.
- Cloudflare Worker relay example, and end-to-end synchronization over loopback
  TCP, Unix sockets, WebSocket, mutual TLS, and WebSocket inside mutual TLS.
- Export and pending buffers bounded by bytes as well as counts; per-table SQL
  built once and borrowed query parameters.
- Open-time clock/log consistency check, peer-aware pruning with winner
  retention, metadata reset for backup recovery, and explicit schema
  migrations.
- Fuzzed frame decoding, property tests for shuffled delivery, three-peer
  file-backed end-to-end convergence, a two-person offline/restart scenario, a
  randomized four-peer mesh, and crash-after-commit-before-ack recovery.
- Measured performance with method, hardware, query plans, and scaling
  observations in `docs/performance.md`.
- Rust 1.89.0, the declared MSRV, passes the full all-features test suite.

Not implemented or not verified: QUIC/Iroh transports, old-peer/new-peer wire
fixtures, true power-loss testing, the full Rust/SQLite version matrix, and
public crates.io release. These are tracked in `todo.md`.

## 12. Cross-language study decisions (2026-12-08)

Evidence and source references are in `research.md` §14. Each row is one
studied mechanism, not one library. "Adopted" items are implemented in this
change; "deferred" items have a prerequisite and a `todo.md` entry; "rejected"
items must not be reintroduced without new evidence.

| Mechanism | Source studied | Decision | Reason |
|---|---|---|---|
| Per-column dominance when an insert replaces a row | Automerge/Loro per-field merge; CR-SQLite column CRDTs | **adopted** | Comparing only the presence stamp let delivery order decide between a concurrent insert and a newer column update. `merge_insert_over` now keeps a column whose logged winner is newer than the incoming insert. |
| LWW update/delete of a row with no logged provenance | CouchDB sibling revisions; SQLite session conflict callback | **adopted** | The insert path already refused to overwrite an untracked row. Update and delete now return a typed conflict instead of silently overwriting or deleting local data. |
| Refuse a rekey to an identity recorded as a peer, parked origin, or pruning boundary | TiKV/node identity; PouchDB session identity | **adopted** | Two live replicas claiming one identity cannot be reconciled; the check is cheap and closes the duplicate-identity path. |
| Reject a mismatched identity before metadata migration | etcd/TiKV initialization ordering | **adopted** | A refused open must not modify the database. Version-1 databases now stay at version 1 when the configured identity does not match. |
| Fill a mixed-origin batch to its limit | ElectricSQL chunking; Kafka segment sizing | **adopted** | The `limit / origins` share under-filled a batch whenever one origin was short. Two fair-share passes now use the remaining capacity. |
| Typed "history pruned" + snapshot, never a silent reset | etcd `ErrCompacted`; Kafka `OutOfRangeException`; TiKV snapshot | **already adopted** | `HistoryPruned` plus baseline/snapshot is the correct contract; the study confirms the failure should stay typed. |
| Durable checkpoint only after the receiver commits | CouchDB `_changes` checkpoint; Litestream position | **already adopted** | Acks carry the receiver's committed prefix; sender progress is stored only from those acks. |
| Two-sided session history for checkpoints | CouchDB/PouchDB checkpoint `history` | **deferred** | Replicord records a single prefix per peer and already treats a lower summary as conservative. Session history only matters if peer progress can regress in a way that harms pruning; it currently cannot. |
| Resumable, chunked snapshot transfer | ElectricSQL `LogOffset` + chunk cache; PowerSync checkpoint invalidation; Firestore resume token | **deferred** | Needs wire protocol v2: snapshot chunk frames, temp storage on the receiver, and an invalidated-offset error. Listed in `todo.md`. |
| Checkpoint identity/checksum | PowerSync write checkpoints | **deferred** | Requires a wire/storage field. Exact summaries make stale progress safe today. |
| Bloom/have summary | Automerge sync `Have` + bloom | **deferred** | Exact vectors are bounded at 4096 origins and have no false positives. Revisit only with a measurement. |
| Span version vectors | Loro `VersionVector` `(start,end)` | **deferred** | A size optimization for summaries; no correctness gain for contiguous counters. |
| Dependency-keyed pending queue | Loro `PendingChanges`; Replicord pending table | **already adopted** | Operations with missing deps are parked and drained after their predecessors arrive. |
| First-class observed-remove set / counter CRDT | AntidoteDB add-wins set; CR-SQLite CRDTs | **deferred** | Requires dot-based causal context per element. Custom resolvers and append-only logs cover the current scope. |
| Timestamp-based vector-clock pruning | Riak `vclock:prune/3`; Dynamo §4.4 | **rejected** | The source paper states that descendant relationships cannot be derived after truncation. Replicord prunes operations, never causal metadata. |
| Silent offset reset on retention | Kafka `auto.offset.reset=latest` | **rejected** | A reset would skip data. Replicord fails with `HistoryPruned` and requires a snapshot. |
| Sibling revisions as conflict storage | CouchDB MVCC revisions | **rejected** | Replicord stores the rejected operation in `_replicord_conflicts`; keeping multiple row versions would break the SQL table contract and the single-row model. |
| Server-side query/sync rules | ElectricSQL shapes; PowerSync sync rules | **rejected** | A central query engine contradicts the schema-agnostic, no-central-service core. Policies and custom resolvers are the extension point. |
| Wall-clock `lastPulledAt` checkpoints | WatermelonDB | **rejected** | Replicord forbids clock-based causal ordering; counters and Lamport values are the only ordering inputs. |
| Database/WAL copying as sync | Litestream shadow WAL | **rejected** | Prohibited by the project rules and incompatible with the schema-agnostic core; logical operations and snapshots are the supported path. |
| Worker relay hardening | Cloudflare Workers limits docs (2026-12-08) | **adopted** | Set `binaryType = "arraybuffer"` before `accept()` (new default is Blob), reject non-ArrayBuffer messages, handle origin-connect failure, and document the 32 MiB message limit, 100k requests/day, 10 ms CPU, and private-address restriction. |
