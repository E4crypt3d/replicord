# Replicord — Phase 1 Research Report

**Date of research:** 2026-12-07
**Status:** Research complete; no implementation code written yet.
**Method:** Claims below were checked against primary sources where possible (project READMEs/source, SQLite documentation, crates.io API, official Rust release channel). Secondary sources are labelled. Anything not verified is called out explicitly.

---

## 1. Executive summary — build vs adopt

**Recommendation: BUILD a new crate, but compose it almost entirely from mature, permissively licensed primitives; do not reimplement cryptography, transport, serialization, or SQLite itself.**

No existing project satisfies the full requirement set:

- **CR-SQLite** is the closest prior art and is production-adjacent, but it is a C/Rust loadable SQLite extension with CRR-only table rules (no non-PK UNIQUE constraints, no checked foreign keys, restricted CHECK constraints), no application-defined conflict resolvers in the current history-free design, and its causal event-log design (the part that would allow custom merge) is explicitly described as a future v2, not a shipped release.
- **Ditto** is proprietary/closed-source and a document database, not an embeddable Rust SQLite crate.
- **Loro** and **Automerge** are excellent, actively maintained CRDT libraries with version-vector-based sync, but they replace the data model with CRDT containers/documents; they do not replicate arbitrary existing SQLite schemas and do not capture changes from SQL writes.
- **Iroh** and **libp2p** are transports, not replication engines.
- **SQLite's session extension** is a proven *change-encoding/conflict-callback* primitive, but it is connection-scoped, not a durable cross-crash operation log, has no causal metadata, and cannot be the sole replication mechanism.

Adopting any single project would force a compromise on one of: arbitrary SQLite schemas, custom merge policies, Rust-native ergonomic API, or license/self-hosting constraints. Extending CR-SQLite is the only credible "adopt" path, but it would mean maintaining a fork of a C extension and implementing the v2 event log — effectively the same work as building, with less control over the public API.

**Therefore:** build `replicord` as an embeddable Rust crate, borrow proven ideas (causal length/tombstones + per-column clocks from CR-SQLite; version-vector/interval missing-change detection and bloom-style "have" messages from Automerge/Loro; trigger-based transactional capture from SQLite practice), and keep Iroh/libp2p as optional feature-gated transports.

---

## 2. Existing-project comparison

"Arbitrary schema" means: can an existing application table with its own PRIMARY KEY, indexes, FKs, UNIQUE/CHECK constraints be replicated without redesigning it?

| Project | Maintained (verified) | Multi-writer / offline | P2P | Central service required | Arbitrary SQLite schema | Concurrent updates / deletes | Production suitability | License | Integration complexity | Verdict |
|---|---|---|---|---|---|---|---|---|---|---|
| **CR-SQLite** (`vlcn-io/cr-sqlite`) | Active: CI badges, MIT license, recent release tags/re pushes (index reported last push 2026-08-10, ~3.8k stars — secondary source, re-verify before release) | Yes — multi-master, offline writes | Transport-agnostic; sync via `crsql_changes` over any network | No | **No** — tables must be upgraded to CRRs; explicit non-null PK; no checked FKs, no UNIQUE except PK, restricted CHECK ([constraints](https://vlcn.io/docs/cr-sqlite/constraints)) | Column CRDTs (LWW by default, fractional index; counter documented as not yet supported; observe-remove set per README); causal length (`cl`) for delete/reinsert; **no user-defined resolvers in v1**; custom merge + event log is v2, not shipped | Closest to production of the options; ~2.5x slower inserts into CRRs per README; requires extension load on every connection | MIT | Medium-high: loadable extension, custom SQL functions, altered workflow for schema changes (`crsql_begin_alter`/`commit`) | **Study and borrow ideas; do not adopt wholesale** |
| **Ditto** | Active commercial product | Yes — local-first, CRDT, offline | Yes — Bluetooth/Wi-Fi/LAN + cloud | Cloud/license for managed features; proprietary service | No — document database, not SQL | Vendor CRDT implementation (closed) | Product-proven but closed source; not embeddable as a Rust dependency | **Proprietary/commercial** ([license terms](https://ditto.com/legal/supplemental/license)) | SDK integration, licensing | **Reject** |
| **Loro** (`loro-dev/loro`, crate `loro` 1.20.0, updated 2026-12-04) | Very active | Yes — local-first CRDT, offline | Yes — transport-agnostic sync; two message exchanges; pending ops for missing dependencies | No | No — CRDT containers (text, list, map, tree, counter), not SQL tables | Version vectors, frontiers, op-log/state separation, pending ops, fancy CRDTs | Mature library for its domain; not a DB replication layer | MIT | Medium if app adopts its data model; high if keeping SQL | **Optional future CRDT backend; study sync/pending-op design** |
| **Automerge** (Rust crate 0.12.0, updated 2026-09-16) | Active | Yes — JSON-like CRDT document | Yes — sync protocol over reliable in-order stream; bloom-filter "have" messages | No | No — nested maps/lists, not SQL | CRDT merges; sync state per peer; `Have`/bloom filters to request missing changes | Mature for its domain; Rust stack actively developed | MIT | Medium/high: replace persistence model | **Study sync protocol; do not adopt as core** |
| **Iroh** (crate 1.6.0, updated 2026-12-02) | Very active | Transport only | Yes — QUIC, hole-punching, optional public relays | No; relays optional fallback | N/A | N/A | Production transport (used by real apps); not a database | MIT OR Apache-2.0 | Low-medium | **Adopt as optional transport feature** |
| **libp2p** (Rust 0.57.1, MSRV 1.88) | Active | Transport only | Yes, modular | No | N/A | N/A | Mature but heavier dependency surface | MIT | High | Optional alternative transport; not default |
| **SQLite session extension** (built into amalgamation since 3.13; disabled by default) | Part of SQLite 3.55.0 (released 2026-12-07) | Captures per-connection changes; not multi-master by itself | No | No | Partial: requires declared PRIMARY KEY; no virtual tables; NULL-PK rows ignored | Conflict callback with replace/abort/omit; no causal metadata; changes coalesced within a session | Proven primitive; the C `sqlite3changeset_apply()` path had a reported heap-overflow advisory for builds before 3.54.0 ([GHSA-6w9f-4x4x-x559](https://github.com/advisories/GHSA-6w9f-4x4x-x559)) | Public domain / SQLite license | Medium via `rusqlite` `session` feature | **Use selectively (explicit mode / change encoding), not as the durable log** |
| **SQLite triggers + WAL** | Core SQLite feature | Yes, when log insert is in the same transaction | N/A | No | Yes — works with existing tables | Application-controlled | Production-proven; capture is atomic with business transaction | SQLite license | Low | **Primary capture mechanism** |
| **libSQL / Turso replication** | Active | Server-centric replication | No | **Yes — server** | SQLite-compatible fork | Server-driven | Not P2P | MIT (client) | — | Reject (violates no-central-server) |
| **ElectricSQL** | Active | Server-backed sync engine | No | **Yes — Electric server** | SQLite-compatible | Server-driven | Not P2P | Varies | — | Reject |
| **walship** (crate 0.1.2, new in 2026) | Very new | Primary→replica WAL frame shipping | No | No, but one-way | Exact file replica | None | Experimental, single-primary | Check crate metadata before use | — | Reject for multi-writer |
| **loomabase / crdt-sync** (GitHub) | New/small | Local-first experiments | Server/websocket | Often yes | Varies | Varies | Not production-proven | Varies | — | Inspiration only |

### What to adopt from each

- **CR-SQLite:** per-column clocks + `col_version`/`db_version`/`site_id`, causal length (`cl`) for deletes and re-inserts, `crsql_changes`-style "select changes since version X excluding site Y" API, clock tables (`__crsql_clock`) as a proven layout. **Avoid:** CRR-only schema restrictions and built-in-only conflict rules.
- **Automerge:** per-peer sync state, `Have` + bloom filter summary to request only missing changes, sync over reliable in-order streams, explicit protocol version/capability flags (`MessageVersion`, `Capability`). **Avoid:** document model.
- **Loro:** version vectors with explicit `pending` ranges for out-of-order/missing dependencies; op-log vs state separation; shallow snapshots/redaction for compaction ideas. **Avoid:** replacing SQL.
- **SQLite session extension:** changeset/patchset encoding and conflict callback taxonomy. **Avoid:** relying on it as the only durable capture path.
- **Iroh:** dial-by-public-key, QUIC streams, optional relays, ALPN protocol separation. **Adopt behind a trait, feature-gated.**

---

## 3. Latest dependency & version table (verified 2026-12-07)

Versions from crates.io API; licenses/MSRV from each published version's metadata. "Decision" reflects this project's needs, not a claim that alternatives are bad.

| Concern | Selected | Verified latest stable | License / MSRV | Alternatives considered | Decision rationale |
|---|---|---|---|---|---|
| Toolchain | Rust **1.100.1** (official stable channel; local toolchain currently 1.99.1 — needs `rustup update`) | 1.100.1 (2026-11-25) | — | Stay on 1.99.1 | Use latest stable for development; set crate MSRV conservatively (see below) |
| SQLite engine | SQLite **3.55.0** (released 2026-12-07) via `libsqlite3-sys 0.40.0` (bundles **3.54.1**, verified from crate's `sqlite3.h`) | 3.55.0 / 0.40.0 | SQLite license / MIT, MSRV 1.88 | System SQLite, `sqlx` | Use `rusqlite` + `libsqlite3-sys` bundled for reproducibility; require ≥3.54.0 where session apply is used; allow system SQLite via feature. Re-verify bundled version before release |
| SQLite bindings | `rusqlite` **0.43.0** | 0.43.0 (updated 2026-11-15) | MIT, MSRV 1.89 | `sqlx 0.9.1`, `sqlite 0.37.4`, `tokio-rusqlite 0.10.0` | Ergonomic, direct access to hooks/session/WAL/authorizer; synchronous core wrapped in `spawn_blocking`; `session` and `preupdate_hook` features verified in Cargo.toml |
| Async runtime | `tokio` **1.54.1** | 1.54.1 | MIT, MSRV 1.85 | async-std, no async | De-facto standard; needed by quinn/iroh; keep DB work off async threads |
| Serialization | `serde 1.0.229` + `postcard 1.2.0` (schema-evolving, no self-describing overhead); optional `prost 0.14.6` if protobuf desired | as listed | MIT/Apache-2.0; postcard MSRV 1.88; prost Apache-2.0 | `bincode 3.0.0`, JSON, protobuf | Postcard gives compact deterministic encoding with serde; version the wire envelope explicitly. Revisit after benchmarks. Avoid serde_json for the hot path |
| Compression | `zstd 0.14.5` optional; `lz4_flex 0.14.2` alternative | as listed | BSD-3-Clause / MIT | none, gzip | Feature-gated; only for batches above a size threshold; measure before enabling |
| Transport (default) | TCP + `rustls 0.23.48` (and/or `quinn 0.11.12` for QUIC) | as listed | rustls: Apache-2.0 OR ISC OR MIT; quinn: MIT OR Apache-2.0 | raw TCP (insecure), libp2p | Start with TCP+rustls; source-verified ED25519 support and mandatory client-cert verification make pinned self-signed peer certs viable; QUIC and iroh behind features |
| Certificate generation | `rcgen 0.14.12` (updated 2026-12-07) | 0.14.12 | MIT OR Apache-2.0, MSRV 1.88 | hand-built X.509, `openssl`/`ring` | Generate self-signed Ed25519 peer certificates; used under MIT option; verify Ed25519 signing in Phase 4 test |
| Optional P2P | `iroh 1.6.0` feature `transport-iroh` | 1.6.0 | MIT OR Apache-2.0, MSRV 1.91 | `libp2p 0.57.1` (MIT, MSRV 1.88) | Iroh gives dial-by-key, hole-punching, optional relays with small API; libp2p can follow |
| Identity / signatures | `ed25519-dalek 3.0.0` | 3.0.0 | BSD-3-Clause, MSRV 1.85 | ring, p256 | Small stable public keys = peer identity; deterministic signatures; audited ecosystem |
| AEAD (if not using TLS) | `chacha20poly1305 0.11.0` or `aes-gcm 0.11.1` | as listed | MIT/Apache-2.0, MSRV 1.85 | `ring 0.17.14` (Apache-2.0 AND ISC; last updated 2025-03-11) | Prefer TLS 1.3 via rustls for full connections; AEAD for at-rest log encryption if needed later |
| IDs | `uuid 1.29.3` (v7/v4) or internal `(peer_id, counter)` | 1.29.3 | Apache-2.0 OR MIT, MSRV 1.89 | ULID 3.0.0 | Operation identity will be `(peer_id, counter)`, not time-based; UUID only for non-causal resource IDs |
| Errors / logging | `thiserror 2.0.21`, `anyhow 1.0.105`, `tracing 0.1.44` | as listed | MIT/Apache-2.0, MIT | log, eyre | Library uses typed errors via thiserror; anyhow only in examples/tests/binaries |
| Testing | `proptest 1.12.0`, `rstest 0.29.1`, `tempfile 3.27.0`, `criterion 0.8.2` | as listed | MIT/Apache-2.0 etc. | quickcheck 1.1.0 | Proptest for convergence under shuffled delivery; rstest for peer-count matrices; criterion for benchmarks |
| MSRV policy | Start at **1.91** (iroh requirement) but keep iroh optional; core/sqlite can target **1.89** | — | — | 1.100.1 | Avoid raising MSRV for optional transports; document in README and CI |

**License decision (confirmed by user 2026-12-07): the crate is MIT-only.** All selected dependencies are permissive (MIT, dual MIT/Apache-2.0, BSD-3-Clause, ISC, Apache-2.0, SQLite license); dual-licensed dependencies are used under their MIT option. No GPL/AGPL/SSPL dependencies are planned. Verify `cargo deny` in CI.

**Known dependency caveats:**
- `libsqlite3-sys` bundled SQLite (3.54.1 in 0.40.0) trails upstream 3.55.0 (released the same day as this report). The crate remains usable; do not depend on 3.55.0-only syntax in phase 2–4.
- SQLite session extension must be compiled with `-DSQLITE_ENABLE_SESSION -DSQLITE_ENABLE_PREUPDATE_HOOK` (enabled by `rusqlite`'s `session` feature). A reported heap-overflow advisory affects `sqlite3changeset_apply()` in builds before 3.54.0 — pin ≥3.54.0 wherever apply is used and re-check the advisory before release.
- `bincode 3.0.0` was last updated 2025-12-16; postcard is more actively updated (2026-11-29) and is better suited to `#[non_exhaustive]`/versioned envelopes.
- `ring` is mature but older (last update 2025-03-11) and has a restrictive combined license; prefer rustls' default provider choices and ed25519-dalek unless a specific need arises.

---

## 4. Architecture analysis and chosen design

### 4.1 Causal metadata — trade-offs

| Strategy | Strengths | Weaknesses | Fit |
|---|---|---|---|
| Wall-clock timestamps | Simple | Clocks unsynchronized; tie-breaking fragile; unsafe for ordering | **Rejected** (explicit requirement) |
| Lamport clock (scalar) | Tiny; total order possible with `(counter, peer)` tie-break | Does not express causality; cannot detect missing operations | Use only for LWW tie-breaking, not causality |
| Version vector (per-peer counters) | Expresses "what I have seen"; detects missing ops; compact for small peer sets | Per-op cost grows with peer count; cannot represent concurrent siblings without dots | Use as the fan-out/interval summary |
| Dotted version vector (op id = `(peer, counter)` + dependency VV) | Unique op identity, exact dependency tracking, idempotent apply, supports out-of-order and holes | Metadata heavier than Lamport | **Chosen** |
| CRDT causal length / per-column clocks (CR-SQLite) | Proven for delete/reinsert and column-level concurrency in SQLite | Ties merge rules to CRDT semantics; no custom resolvers in v1 | Borrow per-column clocks + causal length for tombstones |

**Decision:** every operation has a stable id `(origin_peer_id, counter)` with a per-origin monotonically increasing counter (no gaps for locally generated ops). Each op carries a compact dependency vector (or dependency interval summary) describing what its author had seen. A Lamport value is included **only** as a deterministic LWW tie-breaker together with the origin id. Delivery order never affects convergence.

### 4.2 Change capture — the atomicity invariant

**Invariant:** a business transaction and its replication-log entries commit atomically; rollback removes both; a crash cannot leave a business change unlogged.

- Use **SQLite `AFTER INSERT/UPDATE/DELETE` triggers** on registered tables, writing into the replication log inside the *same transaction* as the application's SQL. Triggers see `OLD`/`NEW` values, so no post-commit hook is required.
- `AFTER UPDATE OF <column>` triggers and per-column log rows enable concurrent updates to different columns to merge without clobbering.
- The `preupdate_hook` (rusqlite `preupdate_hook` feature) is useful as an optimization/cross-check for old values, but **not** as the durability mechanism (it is connection-local and fires during statement execution).
- The session extension may be used for the *explicit replication* API (submit a changeset + causal metadata) and as an alternative change encoder, but not as the only log.
- WAL mode + `synchronous=FULL` (configurable) for the metadata/op log; explicit `fsync`/checkpoint discipline before advancing sync cursors.

Unsupported/limited SQLite features to document: virtual tables (no triggers), tables without a usable primary key, `WITHOUT ROWID` initially (evaluate), generated columns, schema changes on registered tables require an explicit migration handshake, `INSERT OR REPLACE`/`UPSERT` semantics need careful capture of implicit deletes, and `PRAGMA writable_schema` hacks.

### 4.3 Operation log and missing-change detection

Tables in a private `_replicord_*` schema:
- `_replicord_meta`: `schema_version`, `protocol_version`, `node_id`, local counter, capabilities, schema fingerprint.
- `_replicord_ops`: op id (origin,counter), dependencies, table, primary key, column, before/after values, causal length, lamport, transaction id, origin, insertion seq. Indexed by `(origin, counter)`, `(table, pk)`, `txn_id`.
- `_replicord_peers`: per-peer contiguous applied prefix + set of holes, last-seen, capabilities, authorization state.
- `_replicord_conflicts`: reported unresolved conflicts for application inspection.

Sync state machine (versioned):
1. **Handshake** — protocol version + capability negotiation, peer identity proof, schema fingerprint.
2. **Summary exchange** — per-origin contiguous prefix + holes (version-vector/interval form; optionally bloom-style "have" filter for large histories).
3. **Batch transfer** — ops missing at the receiver, bounded by count/bytes, ordered by origin/counter.
4. **Durable apply** — validate, merge per policy, insert op id into dedupe table, write user rows and log/metadata **in one transaction**.
5. **ACK** — only after commit is durable. Advance the sender's cursor only on ACK.
6. **Repeat** until both summaries match; re-run on reconnection.

Idempotence: `(origin, counter)` primary key + dedupe check before apply. Out-of-order: buffer ops with missing dependencies in `_replicord_pending` until dependencies arrive; never advance the applied prefix over a hole. Replay protection: handshake nonce + per-peer counters + dedupe.

### 4.4 Conflict resolution

Per-table/per-column policy enum, e.g. `Lww { tie_break: (lamport, peer_id) }`, `LastWriterWinsColumn`, `Counter`, `SetAdd/Remove`, `AppendOnly`, `Custom(Arc<dyn Resolver>)`, `ReportOnly`, `SoftDeleteTombstone`. Rules:
- LWW is **opt-in**, deterministic, and never the default for arbitrary tables.
- Different columns of the same row can follow different policies (per-column clock rows).
- Concurrent update vs delete is resolved by an explicit policy (delete-wins / update-wins / report), never silently.
- Custom resolvers receive both values plus causal metadata and return a decision; the result is logged as a new local op so all peers converge.
- Unresolvable conflicts are written to `_replicord_conflicts` and surfaced through an API; no change is silently discarded.

### 4.5 Garbage collection

Never delete an op that a supported peer may still need. Track per-peer ACKed contiguous prefixes; only prune below `min(acked_prefix)` across *known* peers, with a configurable retention window and an explicit "peer removed" operation. Tombstones (causal length) must outlive the longest supported offline interval. Provide `rebuild_metadata()` and a controlled full-resync path for restoration/backup scenarios.

### 4.6 Deep mature-library analysis (revision pass, 2026-12-07)

**CR-SQLite (docs + repository source layout).** Table CRDTs are Grow-Only Set, Delete-Wins Set, or Causal Length Set, with CLS as the default ([table CRDTs](https://vlcn.io/docs/cr-sqlite/crdts/table-crdts)). Column CRDTs default to LWW; concurrent writes are broken by taking the largest value; fractional index is supported, but the column-CRDT docs say **counter is not yet supported** even though the README lists it as in progress ([column CRDTs](https://vlcn.io/docs/cr-sqlite/crdts/column-crdts)). Networking is explicitly transport-agnostic: whole-CRR sync works by tracking the latest change seen from the other database and replying with changes since that point ([background](https://vlcn.io/docs/cr-sqlite/networking/background)). The same page warns that messages may arrive out of order and that bookkeeping **must not mark a version as received before earlier versions** — the same contiguous-prefix/hole rule chosen in §4.3. Partial/multi-tenant sync is documented as still in development, and the causal-consistency deep dive is "to be published" ([causal consistency](https://vlcn.io/docs/appendix/causal-consistency)). Therefore: borrow causal length, clock tables, the changes-since query shape, and the out-of-order warning; reject LWW-by-default, CRR schema constraints, absence of custom resolvers, and reliance on unfinished v2 features.

**Loro.** OpLog and DocState are deliberately separated; version vectors are O(number of peers) and used for sync, while frontiers are O(1–2) and used as checkpoints, with conversion between them ([version vector](https://loro.dev/docs/concepts/version_vector)). Pending ops are a first-class, persistable concept distinct from snapshots ([sync](https://loro.dev/docs/tutorial/sync), [oplog/docstate](https://loro.dev/docs/concepts/oplog_docstate)). Crucially, Loro's own guidance says CRDTs *merge, they do not reject*: hard invariants, exclusive ownership, uniqueness, write-time authorization, and financial transactions require coordination, not convergence ([when not to rely on CRDTs](https://loro.dev/docs/concepts/when_not_crdt)). This supports keeping SQL constraints and application-controlled conflict resolution in Replicord, and using CRDT semantics only where explicitly configured.

**Automerge.** Its sync protocol assumes a reliable in-order stream, keeps a state per peer, and uses `Have`/bloom-filter summaries to request only missing changes, with explicit message-version and capability flags ([sync module](https://docs.rs/automerge/0.12.0/automerge/sync/index.html)). Borrow the summary and capability design; Replicord additionally needs durable-log replay and pending-op buffering because peers may be offline for months and transports may reorder.

**Iroh / libp2p.** Transport-only, as established in §2. Iroh's dial-by-public-key and optional relays remain feature-gated behind `Transport`; no database semantics leak into them.

**Security/auth feasibility (source-verified).** The rustls 0.23.48 source maps `SignatureScheme::ED25519` to the webpki ED25519 verification algorithm in its ring crypto provider (`rustls/src/crypto/ring/mod.rs`, `rustls/src/webpki/verify.rs`), and `WebPkiClientVerifier` supports mandatory client certificates with pinned trust anchors and CRLs ([docs](https://docs.rs/rustls/0.23.48/rustls/server/struct.WebPkiClientVerifier.html)). `rcgen 0.14.12` (MIT OR Apache-2.0, MSRV 1.88, updated 2026-12-07) is available for certificate generation. **Revised design:** peer identity is an Ed25519 public key carried in a self-signed X.509 certificate; TLS 1.3 mutual auth pins the peer certificate as a trust anchor, and the verified certificate is the source of the peer id — no custom signature protocol is needed. Phase 4 must verify rcgen's Ed25519 signing API by executable test before relying on it. Caveat: webpki path validation respects certificate validity periods, so rotation and long-lived certificates need explicit tests.

### 4.7 Capture correctness gaps resolved (second revision pass, 2026-12-07)

**Echo amplification.** Applying a remote operation writes to a user table, which fires the same capture trigger and would create a new local operation for every applied remote change. Deduplication by `(origin, counter)` does not prevent this: the echoed op has a fresh local counter.

**Why a TEMP-table guard does not work.** SQLite's [CREATE TRIGGER](https://sqlite.org/lang_createtrigger.html) docs state that non-TEMP triggers may only query or modify objects in their own schema, while a TEMP trigger on a non-TEMP table fires only for the connection that defined it (§2.1 and §7). A guard table in `temp` therefore cannot be read from a main-schema trigger, and TEMP triggers would miss writes from other connections.

**Chosen mechanism.** Main-schema triggers with `WHEN replicord_capture_enabled()`. The function is registered per connection by rusqlite; the apply path holds a connection-local in-memory flag set false for the duration of the apply transaction and restored on commit or rollback. The flag is never persisted, so a crash resets it. Writes to registered tables must use Replicord-managed connections; other writers will fail with "no such function", which is documented as an explicit limitation ([application-defined functions](https://www.sqlite.org/appfunc.html)).

**Other capture edge cases.** `UPDATE OF col` fires when the column appears in the SET clause, not when its value actually changes, so per-column triggers use `AFTER UPDATE ... WHEN OLD.col IS NOT NEW.col`. Primary-key changes are represented as a delete followed by an insert, since the primary key is row identity (the session extension likewise cannot express PK updates). Generated columns cannot be assigned and are excluded. A connection-local `_replicord_txn_id()` function groups operations from one multi-table transaction.

---

## 5. Backward-compatibility strategy

1. **Semantic versioning** for the public crate; breaking changes only in minor pre-1.0 or major post-1.0, with an upgrade guide.
2. **Stored metadata version** (`schema_version`) migrated by explicit, forward-only SQL migrations inside a transaction; no silent history deletion; migrations are tested from every prior version.
3. **Versioned wire protocol**: first frame carries magic + `protocol_version` + capabilities; peers negotiate the highest mutually supported version and fail with a clear typed error otherwise (never corrupt data).
4. **Stable op identity** `(peer_id, counter)` and append-only log format; serialization must use additive, versioned envelopes (serde with explicit struct versions; no untagged enums in the wire format).
5. **Compatibility tests** in CI: old-client ↔ new-client sync, mixed metadata versions, downgrade refusal.
6. **Deprecation policy**: announce in a `CHANGELOG`, keep at least one minor release of compatibility, provide migration command/docs.
7. **No promise across incompatible versions**: if metadata or protocol negotiation fails, report a typed incompatibility error path and require controlled resync.
8. **Latest *and* recent versions must work.** Do not design only for the newest toolchain/library:
   - Rust: current stable (1.100.1 observed 2026-12-07), the two preceding stable releases where dependency MSRVs permit, and the declared MSRV (1.89 core/sqlite; 1.91 with iroh).
   - SQLite: bundled `libsqlite3-sys` engine and recent system SQLite (≥3.45.3 for linking; ≥3.54.0 with session `changeset_apply`); test upstream latest (3.55.0 observed 2026-12-07) when available.
   - Wire/metadata: current plus previous version; CI must run old↔new peer and old-db↔new-crate tests.

---

## 6. Proposed crate architecture (simplified from the 6-crate sketch)

```
replicord/                      # workspace root
├── crates/
│   ├── replicord/              # facade: builder API, examples-friendly surface
│   ├── replicord-core/         # types, op model, causal metadata, policies, protocol state machine (no I/O)
│   ├── replicord-sqlite/       # schema/migrations, triggers, op log, transactional apply
│   ├── replicord-transport/    # Transport trait + TCP/rustls; feature-gated quinn/iroh/libp2p
│   └── replicord-testing/      # shared harness, fault injection, property-test generators
├── examples/                   # two-peers, offline-reconnection, custom-conflict-resolution
├── benches/                    # criterion benchmarks (no invented numbers)
├── tests/                      # cross-crate integration tests, old/new version tests
├── docs/                       # architecture, protocol, conflicts, security, recovery, limitations
├── research.md, plan.md, todo.md
└── README.md
```

Crates avoided as separate units: `replicord-crypto` and `replicord-protocol` (thin layers over audited libraries and a few state structs respectively) — keep them as modules in `core`/`transport` until there is a real reuse boundary. Add them later only if warranted.

---

## 7. Roadmap (see `plan.md` / `todo.md` for executable checkboxes)

1. **Phase 1 — Research & architecture** (this document): ✅ complete.
2. **Phase 2 — Minimal working replication**: two peers, durable log, incremental exchange, idempotent apply, reconnection/catch-up.
3. **Phase 3 — Conflict resolution**: dotted version vectors, per-table/per-column policies, tombstones, concurrent-write tests.
4. **Phase 4 — Networking & security**: transport trait, TCP+rustls, peer authentication, authorization, validation.
5. **Phase 5 — Production hardening**: crash recovery, GC, schema compatibility, benchmarks, property tests, fault injection.
6. **Phase 6 — Public release**: examples, full docs, license, CI, deprecation policy, release checklist.

---

## 8. Risks and design decisions

**Risks**
- Trigger-based capture can add meaningful write overhead; must be measured, not assumed.
- `AFTER UPDATE` triggers do not naturally express "which column changed" without column-specific triggers or preupdate hooks; metadata size can grow.
- GC safety with peers offline for months is fundamentally a policy decision: defaults must be conservative and explicit.
- Custom conflict resolvers must be deterministic or they break convergence; needs documented constraints and tests.
- Restored-from-backup databases can have replayed/rolled-back counters; detection and controlled resync needed.
- Protocol/serialization compatibility is easy to break accidentally; needs CI guardrails (`cargo semver-checks`, versioned fixtures).
- Session extension advisory and SQLite bundled-version lag need tracking.

**Design decisions (resolved 2026-12-07)**

1. **Platforms — user decision.** Desktop, server and mobile. The crate must work anywhere a supported Rust toolchain and SQLite build run; no platform-specific assumptions belong in the core. WASM is a planned target: it is not claimed as supported until a browser SQLite build and its tests are verified.
2. **MSRV — settled earlier.** 1.89 for the core and SQLite crates; 1.91 only when the optional iroh transport is enabled.
3. **License — user decision.** MIT-only.
4. **CRDT scope — decision from the library survey in §12.** v1 keeps report-only conflicts as the default, with opt-in scalar LWW, named custom resolvers, append-only and tombstone policies. It does not build in counter, set, text, list or fractional-index CRDT container types; they are not closed off. The policy registry and versioned protocol leave room for opt-in, versioned additions, and applications can express the same behavior today with custom resolvers or append-only rows. Robustness takes priority over breadth: deterministic convergence, typed conflicts, bounded memory and crash-safe apply are required for every policy, present or future. CR-SQLite, the closest mature SQL-row replication project, makes LWW the default column CRDT, provides a dedicated fractional-index column with its own generator API, and explicitly does not support counters (`vlcn.io/docs/cr-sqlite/crdts/column-crdts`, retrieved 2026-12-07). Loro and Automerge provide counters and text/list/map, but as container types in their own document models with their own operation logs (`loro-internal-1.20.0/src/state/counter_state.rs:16-32`, `src/handler.rs:504`; `automerge-0.12.0/src/value.rs:10-29`). A second data model would break the schema-agnostic SQL design. Applications needing a counter should store an append-only log and aggregate it, or supply a custom resolver; an ordered list can use an ordinary order column under LWW.
5. **At-rest encryption — decision.** Planned but not yet implemented. TLS 1.3 with pinned identities protects data in transit; local SQLite files are not encrypted today. None of the studied replication projects encrypts its operation log, and implementing a new crypto layer would violate the rule against do-it-yourself cryptography. Applications can place the database on an encrypted filesystem or volume. Recorded in `docs/limitations.md`.
6. **Tailoring schema — user decision.** Not a design input. The user described the tailoring application as one example of a class of software, not the target of this crate. §11 remains an illustration only.

---

## 10. Source-level implementation study (2026-12-07)

Method: cloned `vlcn-io/cr-sqlite` main and downloaded crate sources for `loro-internal 1.20.0`, `automerge 0.12.0`, `rusqlite 0.43.0` and `iroh 1.6.0` into `/tmp/opencode/replicord-src`. Claims below cite file and line ranges in those sources; this is observed implementation, not documentation summary.

### CR-SQLite

- `core/rs/core/src/triggers.rs:27-37,68-75,87-95`: all three capture triggers are main-schema `AFTER` triggers with `WHEN crsql_internal_sync_bit() = 0`, calling `crsql_after_insert/update/delete` UDFs. This is the same guard shape as our chosen design, implemented in the extension rather than in Rust.
- `core/rs/core/src/local_writes/after_update.rs:79-97`: a primary-key change is recorded as a delete of the old key, a move of non-sentinel columns, and a create of the new key.
- `core/rs/core/src/local_writes/after_update.rs:102-119`: each non-PK column is compared with `crsql_compare_sqlite_values` before a version bump.
- `core/rs/core/src/changes_vtab_write.rs:28-150`: `did_cid_win` compares column version, then value, then site id as a tie-break when values are equal (the site-id tie-break is gated by a `mergeEqualValues` option).
- `core/rs/core/src/changes_vtab_write.rs:512-641`: causal-length parity marks deletes (`cl % 2 == 0`), older causal lengths are ignored, and out-of-order "missed delete then alive" is explicitly resurrected.
- `core/rs/core/src/changes_vtab_write.rs:661-679`: the sync bit is set and cleared around each merge statement.
- **Decision:** adopt the UDF guard, per-column value comparison, PK-change-as-delete-plus-insert, and causal-length tombstones. Reject LWW-by-default, CRR-only schemas, and the absence of application-defined resolvers.

### Loro

- `src/oplog/pending_changes.rs:21-46`: a parked change keeps the Lamport value it arrived with because it cannot be resolved against the DAG yet, and records `predecessor_needs_recheck`.
- `src/oplog/pending_changes.rs:56-92`: parked changes are keyed by `(PeerID, BTreeMap<Counter, Vec<_>>)` on the **missing dependency**, with `claims`, `awaited`, `used_bytes` and `unresolved_predecessor_count` bookkeeping.
- **Decision:** our `_replicord_pending` table must be keyed by the missing `(origin, counter)`, enforce a byte budget, and re-check predecessors after gaps fill. Version vectors are enough for SQL-row summaries; frontier compression is not needed.

### Automerge

- `src/sync.rs:167-183`: request only dependencies of the peer's advertised heads, deliberately not all queued changes, because orphaned changes can deadlock the exchange.
- `src/sync.rs:190-204`: withhold `have` until our needs are covered by the peer's heads; send `Message::reset` when the peer's `last_sync` hashes are unknown.
- `src/sync.rs:212-233`: skip sending to read-only peers; fall back to sending the whole document when the change set exceeds roughly a third of the graph.
- **Decision:** our summary protocol needs a reset path and a full-resynchronization threshold, and must never advertise a summary while it has unresolved needs.

### rusqlite session extension bindings

- `src/session.rs:25-29`: `Session<'conn>` wraps a `sqlite3_session*` tied to one connection.
- `src/session.rs:106-131`: changesets and patchsets are extracted on demand, not durably logged per transaction.
- `src/session.rs:615` and `:695-723`: apply takes a conflict callback with a fixed conflict taxonomy (DATA, NOTFOUND, CONFLICT, CONSTRAINT, FOREIGN_KEY).
- **Decision:** connection-scoped and causally blind; keep it for the explicit-submit API and optional change encoding, never as the durable log.

### Iroh

- `src/endpoint.rs:537-547,1096,1209`: endpoints configure ALPN lists, dial by endpoint id, and accept on a chosen ALPN.
- `src/endpoint.rs:1850-1866`: additional ALPN identifiers are supported for older compatible protocol versions during a compatibility window.
- **Decision:** use a distinct `replicord/1` ALPN and keep legacy ALPNs only while the wire version is compatible; the transport stays feature-gated.

## 11. Example target application (user-provided, 2026-12-07)

The user supplied the README of the private repo `nexoratechsolutions/tailoring-management-system` as one example consumer, explicitly not as the design target. It was not independently verified; treat it as requirements input only. It must not shape the core API around tailoring tables or business rules: the crate is being released as general open-source infrastructure, and reliability for arbitrary schemas is the priority. It describes a Tauri v2/SvelteKit desktop app with SQLite WAL, versioned migrations, and sync through a Cloudflare Worker + D1. Its current sync already has: a durable outbox row written in the same transaction as the business write, per-branch monotonic sequences, operation-id idempotency, pull cursors advanced atomically with applied changes, a named schema handshake, and these conflict rules: customer LWW with deterministic tie-break, append-only measurement history, order transitions never regressed, append-only design versions, and soft-delete tombstones. Branch-scoped bearer auth, Argon2id login, RBAC and an audit log live above the sync layer; cloud backups and notifications are separate services.

**Stated goal:** branches must converge without D1; cloud may remain optional for backup/notification but sync itself must not depend on it.

| Existing app mechanism | Replicord equivalent |
|---|---|
| Durable outbox in the business transaction | Trigger-written log in the same transaction (Mode A), or explicit `submit_change` (Mode B) |
| Per-branch monotonic sequences | `(peer_id, counter)` operation ids |
| Operation-id idempotency | Primary key on `(origin, counter)` plus dedupe check |
| Pull cursor advanced atomically | ACK only after durable commit; contiguous prefix + holes |
| Named schema handshake | Schema fingerprint in `Hello` |
| Customer LWW with deterministic tie-break | `Lww` policy with `(lamport, peer_id)` tie-break |
| Append-only measurement history / design versions | `AppendOnly` policy |
| Order transitions never regressed | `Custom` resolver validating a monotonic stage |
| Soft-delete tombstones | Tombstone / causal-length policy |
| RBAC and branch authorization | Application-level policy; crate provides peer allowlist and authorization hook |
| SHA-256 verified backups | Application-level; crate provides `rebuild_metadata()` and controlled full resync |

Replicord must not encode tailoring-specific tables or field names in its core. An example will show migration from an outbox-based sync to peer-to-peer replication and removal of the D1 sync dependency.

## 12. Mature CRDT library survey (2026-12-07)

Method: primary project docs and downloaded crate sources, with the `crdt.tech` community index used only to locate projects. Retrieved 2026-12-07.

| Library | Data model | Types | Boundary relevant to Replicord |
|---|---|---|---|
| CR-SQLite | SQLite rows with per-column clocks | LWW for all CRR columns by default; fractional index as a dedicated column CRDT; counters explicitly unsupported | Closest analogue. Borrow LWW, per-column merges and causal-length tombstones; reject its CRR restrictions and dedicated column types as constraints on arbitrary schemas. |
| Loro | Document with a replayable event graph | text, list, movable list, map, movable tree, counter | Rust core, but a document model with its own operation log; not row-based SQL replication. |
| Automerge | JSON document | map, list and text objects | Rust core with networking and storage in a separate `automerge-repo` layer; not row-based SQL replication. |
| Yjs | Shared types over a CRDT framework | `YMap`, `YArray`, `YText` | Web-oriented JavaScript framework; neither Rust nor SQL. |

Evidence: [cr-sqlite column CRDTs](https://vlcn.io/docs/cr-sqlite/crdts/column-crdts), [crdt.tech implementation index](https://crdt.tech/implementations), [Yjs README](https://github.com/yjs/yjs/blob/main/README.md), [Automerge docs](https://automerge.org/docs/) (which describe a network-agnostic data-structure library with bindings in separate libraries), and the source artifacts listed in §13. Loro and Automerge type evidence was read in source, not inferred from their docs: `loro-internal-1.20.0/src/state/counter_state.rs:16-32`, `src/handler.rs:504`, and `automerge-0.12.0/src/value.rs:10-29`.

Decision: keep the SQL row model. Report-only conflicts remain the default; opt-in scalar LWW, custom resolvers, append-only and tombstone policies cover the conflict families without a second data model. Counters, sets, character-level text, fractional ordering and additional transports are planned improvements, not excluded goals. They are not yet built in as first-class column types: today an application can model ordering as an ordinary column and counters as an append-only log, and the versioned policy registry allows dedicated types to be added later without changing the SQL row model.

### Implementation patterns borrowed (2026-12-08)

- **CR-SQLite** keeps a per-table clock table keyed by `(row key, column)` with a `db_version` index (`core/rs/core/src/bootstrap.rs:204-223`) and builds the change query's filters and ordering from the SQLite virtual-table constraints (`core/rs/core/src/changes_vtab.rs:51-140`). Replicord instead keeps one append-only operation log and creates `_replicord_ops_winner` only while a resolved policy needs it; `EXPLAIN QUERY PLAN` confirms that export is a covering index scan and winner lookups stop at the first index entry (`docs/performance.md`).
- **Loro** charges each parked change an estimated byte size and keeps a running `used_bytes` total (`loro-internal-1.20.0/src/oplog/pending_changes.rs:24-42,76-81,268-269`). Replicord copies that idea at the persistence boundary: `max_pending_bytes` bounds the encoded parked operations in addition to the operation count, and the budget is read once per apply transaction.
- **rusqlite** exposes `prepare_cached` (`rusqlite-0.43.0/src/cache.rs:38`); its documentation and independent bulk-insert measurements show that one transaction plus prepared statements is the dominant write optimization. Replicord builds each table's SQL at registration, reuses prepared statements, and borrows text/blob parameters instead of copying them.
- **Rust Performance Book** (`https://nnethercote.github.io/perf-book/heap-allocations.html`) attributes measurable cost to allocation rate. The write and apply paths therefore avoid per-operation SQL formatting, `rusqlite::Value` clones, and a full pending-table scan.
- **Rust API Guidelines** (`https://rust-lang.github.io/api-guidelines/`) motivate the `#[must_use]` pruning report, `Debug` implementations on public handles, and compile-time `Send`/`Sync` assertions for public types (`crates/replicord/tests/api_contract.rs`).

## 13. Sources

- [cr-sqlite README](https://github.com/vlcn-io/cr-sqlite) and [constraints](https://vlcn.io/docs/cr-sqlite/constraints) — CRDT/CRR model, `crsql_changes`, perf note, constraints.
- [SQLite Session Extension](https://sqlite.org/sessionintro.html) — limitations, changeset/patchset, conflict handling, compile flags.
- [SQLite release history](https://www.sqlite.org/changes.html) — 3.55.0 (2026-12-07), session APIs in 3.53/3.51.
- [Rust stable channel manifest](https://static.rust-lang.org/dist/channel-rust-stable.toml) and [rust-lang.org](https://www.rust-lang.org/) — 1.100.1.
- [rusqlite 0.43.0 Cargo.toml](https://docs.rs/crate/rusqlite/0.43.0/source/Cargo.toml) — `session`, `preupdate_hook`, `wal` features, MSRV 1.89, license MIT.
- [libsqlite3-sys 0.40.0 build.rs](https://docs.rs/crate/libsqlite3-sys/0.40.0/source/build.rs) — bundled compile flags; bundled `sqlite3.h` (`SQLITE_VERSION 3.54.1`) verified from crate tarball.
- [crates.io API](https://crates.io/api/v1/crates/<name>/<version>) — versions, licenses, MSRV, update dates for all listed crates.
- [Loro sync docs](https://loro.dev/docs/tutorial/sync) — version vectors, two-message sync, pending ops, import status.
- [Automerge Rust sync module](https://docs.rs/automerge/0.12.0/automerge/sync/index.html) — sync protocol, `Have`/bloom filter, capability/version flags.
- [Iroh README](https://github.com/n0-computer/iroh) — QUIC, hole-punching, optional relays, dual license.
- [rust-libp2p](https://github.com/libp2p/rust-libp2p) — modular transport stack, MIT.
- [Ditto docs](https://docs.ditto.live/home/about-ditto) and [license terms](https://ditto.com/legal/supplemental/license) — proprietary local-first product.
- [GHSA-6w9f-4x4x-x559](https://github.com/advisories/GHSA-6w9f-4x4x-x559) — reported session-extension overflow before SQLite 3.54.0.
- [CR-SQLite table CRDTs](https://vlcn.io/docs/cr-sqlite/crdts/table-crdts), [column CRDTs](https://vlcn.io/docs/cr-sqlite/crdts/column-crdts), [networking background](https://vlcn.io/docs/cr-sqlite/networking/background), [causal consistency](https://vlcn.io/docs/appendix/causal-consistency) — revision-pass source study.
- [Loro version vectors](https://loro.dev/docs/concepts/version_vector), [oplog/docstate](https://loro.dev/docs/concepts/oplog_docstate), [when not to rely on CRDTs](https://loro.dev/docs/concepts/when_not_crdt) — revision-pass source study.
- [rustls 0.23.48 source](https://docs.rs/rustls/0.23.48/src/rustls/index.html) (`crypto/ring/mod.rs`, `webpki/verify.rs`) and [WebPkiClientVerifier docs](https://docs.rs/rustls/0.23.48/rustls/server/struct.WebPkiClientVerifier.html) — ED25519 signature support and pinned mandatory client certificates (verified 2026-12-07).
- [rcgen crate metadata](https://crates.io/api/v1/crates/rcgen) — self-signed certificate generation candidate (verified 2026-12-07).
- [SQLite CREATE TRIGGER](https://sqlite.org/lang_createtrigger.html) and [application-defined functions](https://www.sqlite.org/appfunc.html) — trigger schema restrictions, `WHEN`, and connection-scoped functions (verified 2026-12-07).
- Source study artifacts kept at `/tmp/opencode/replicord-src/`: `cr-sqlite/core/rs/core/src/{triggers.rs,local_writes/after_update.rs,changes_vtab_write.rs}`, `loro-internal-1.20.0/src/{oplog/pending_changes.rs,state/counter_state.rs,handler.rs}`, `automerge-0.12.0/src/{sync.rs,value.rs}`, `rusqlite-0.43.0/src/session.rs`, `iroh-1.6.0/src/endpoint.rs` (retrieved 2026-12-07).
- [CR-SQLite column CRDTs](https://vlcn.io/docs/cr-sqlite/crdts/column-crdts), [crdt.tech implementation index](https://crdt.tech/implementations), [Yjs README](https://github.com/yjs/yjs/blob/main/README.md) — library survey and CRDT type evidence (retrieved 2026-12-07).

## 14. Cross-language source study (2026-12-08)

This section extends §10 and §12. Every claim marked **source** was read from the
repository at the pinned commit in §14.11 on 2026-12-08; line numbers are from
that checkout. Claims marked **docs** come from official documentation and were
not confirmed in source. Nothing here is inferred from a README when the source
was available.

### 14.1 Summary of what the study changes

| System | Mechanism studied | What it solves | Decision for Replicord |
|---|---|---|---|
| etcd | revision compaction + `ErrCompacted` | a reader below the retained revision must re-list instead of receiving a suffix | **adopted in principle** (`HistoryPruned` + snapshot); already implemented |
| TiKV | truncated Raft state + snapshot | a follower too far behind is rebuilt from a snapshot, not a log suffix | **adopted in principle**; already implemented as baseline/snapshot |
| Kafka | log start offset + `OutOfRangeException` | a consumer below retention must reset or fail, never silently skip | **rejected default**; Replicord fails with `HistoryPruned`, never resets silently |
| CouchDB / PouchDB | two-sided `_changes` checkpoint with session history | a restarted replicator does not move its checkpoint backwards | **partly adopted**; acks are durable, but progress is a single prefix per peer |
| ElectricSQL | per-shape `LogOffset` and cached chunks | resumable delivery from an exact offset without re-sending history | **deferred**: needs a wire-level offset/chunk protocol |
| PowerSync | checkpoint invalidation on compaction | a client does not resume from a checkpoint whose bucket data was split | **deferred**: requires checkpoint identity/checksum |
| RxDB / WatermelonDB | pull/push checkpointed batches | simple client protocol over an HTTP backend | **not applicable**; Replicord is peer-to-peer and has no server query layer |
| Automerge | heads + bloom “have” summary | avoid sending changes a peer already has when exact vectors are large | **deferred**: exact version vectors are bounded at 4096 origins |
| Loro | span version vectors + dependency-keyed pending queue | compact summaries and order-independent import | **partly adopted**; pending-by-dependency is implemented |
| Yjs | state vector then diff update | small incremental exchange for CRDT structs | **not adopted**; Replicord exchanges SQL row operations, not CRDT structs |
| CR-SQLite | `crsql_changes` virtual table and sync bit | changes-since-version export and capture suppression | **already adopted**; see §10 |
| SQLite session | `sqlite3changeset_apply` conflict callback | apply with per-conflict policy | **rejected as capture path**; triggers stay for atomicity |
| Litestream | shadow WAL + position recovery | resume replication after a restart without losing frames | **concept adopted**; no database copying |
| Riak | timestamp-based vector-clock pruning | bounds clock size | **rejected**; Dynamo §4.4 documents the causality loss |
| AntidoteDB | dot-based add-wins set | observed-remove set semantics | **deferred**; custom resolvers can express it, no first-class set |
| CockroachDB | rangefeed resolved-timestamp checkpoints | client resume point after disconnect | **deferred**: no streaming checkpoint token in wire v1 |
| Dynamo | vector clocks with truncation | causality without a central clock | **partly adopted** (dotted vectors); truncation **rejected** |
| Firestore / Ditto | local mutation queue / proprietary mesh | offline-first UX | **docs only**, not adopted as dependencies |

### 14.2 etcd: compaction is a typed boundary, not a suffix

Source: `server/storage/mvcc/kvstore.go` @ `93bdce2f78cf`.

- `ErrCompacted` is defined at `:38`; `Range` rejects `rev <= s.compactMainRev`
  at `:209-214`.
- `Compact` at `:282` advances `compactMainRev` and schedules the physical
  compaction at `:220-251`.
- `scheduleCompaction` at `server/storage/mvcc/kvstore_compaction.go:28` calls
  `s.kvindex.Compact(compactMainRev)` at `:35` and writes the finished revision
  at `:70`.

The important contract is behavioural: a client that asks for a revision below
the compacted one gets a typed error and must start again from a current
snapshot/list. It does not get a silently shortened answer. Replicord already
matches this with `HistoryPruned`; the study confirms the error should stay
typed and should never be converted into a partial send.

### 14.3 TiKV: snapshot replaces an unavailable log prefix

Source: `components/raftstore/src/store/peer_storage.rs` @ `5c0a842c3837`.

- The file documents the “force the follower peer to sync the snapshot first”
  case at `:64`.
- On restart, a snapshot raft state ahead of the local state triggers cleanup of
  the existing raft logs at `:172-181`.
- The initial apply state records the first index before a snapshot at
  `:137` and a truncated state at `:218-222`.
- `snapshot()` is at `:297`; `is_initialized()` is at `:362`; snapshot state is
  persisted at `:402`.
- `save_snapshot_raft_state_to` (`:402`) also cleans log entries that the
  snapshot supersedes.

This is the same shape as Replicord's baseline: the snapshot is a state
replacement, and entries below its boundary are not reconstructed. TiKV's
truncated state is a durable statement of “history before this point is not
available”, which is exactly what `_replicord_gc` records.

### 14.4 CouchDB and PouchDB: two-sided sequence checkpoints

Source: `src/chttpd/src/chttpd_db.erl` and
`src/couch_replicator/src/couch_replicator_scheduler_job.erl` @ `3d1cf3c8a923`;
`packages/node_modules/pouchdb-replication/src/replicate.js` and
`pouchdb-checkpointer/src/index.js` @ `f1212d0c138d`.

- CouchDB serves `_changes` at `chttpd_db.erl:119-130`; the query is parsed at
  `:133-175`.
- The replicator schedules a checkpoint at `couch_replicator_scheduler_job.erl:264-272`,
  performs a last checkpoint at `:651-669`, and chooses between `since_seq` and
  a stored checkpoint at `:728-732`. `do_checkpoint` starts at `:848`.
- PouchDB writes the target checkpoint and then the source checkpoint
  (`checkpointer.js:36-55`). `_updateCheckpoint` at `:66-95` stores a session
  id and filters old sessions from `history` at `:79`.
- The replication loop writes the checkpoint only after a completed batch
  (`replicate.js:154`), reads from `changesOpts.since` (`:359`), and updates
  `last_seq` at `:374-377`.

CouchDB's session history prevents a restarted replicator from overwriting a
newer checkpoint with an older one. Replicord has no source-side checkpoint
because both sides are replicas, but the same hazard exists for peer progress:
`record_peer_progress` currently overwrites with the newest ack. An ack is only
recorded after a durable commit, so a correctly functioning peer cannot regress;
a database restored from backup can, and the lower value only makes pruning more
conservative. No code change is required; the invariant is recorded in
`docs/protocol.md`.

### 14.5 ElectricSQL and PowerSync: offsets and checkpoint invalidation

Source: `packages/sync-service/lib/electric/...` @ `3f9809fb0bd8`;
`packages/service-core/src/...` @ `9b380005acc0`.

ElectricSQL:
- `%LogOffset{tx_offset, op_offset}` is defined at `log_offset.ex:13`; offsets
  are constructed and compared at `:51-79`.
- A shape handle resolves with `fetch_latest_offset` at `shape_cache.ex:66-70`;
  `await_snapshot_start` at `:131-163` blocks initial readers until a snapshot
  exists.
- Cached chunks use a 10 MB default threshold (`log_chunker.ex:14-28`), and the
  HTTP layer accepts `offset` and `live` parameters (`serve_shape_plug.ex:225`,
  `:237`).

PowerSync:
- `ReplicationCheckpoint` is part of the sync state at `sync.ts:25`;
  `checkpointUserId` at `:107`; `watchCheckpointChanges` at `:123`.
- Compaction can split bucket data, producing a `checkpoint_invalidated` event
  at `sync.ts:148-160`. The client must wait for a new valid checkpoint instead
  of resuming from the stale one.
- `createWriteCheckpoint` is at `util/checkpointing.ts:9-12`.

Both systems make the resume point explicit and revocable. Replicord has an
exact per-origin prefix and records it only from acks, but it has no wire-level
checkpoint token and no resumable snapshot. That gap is real and is deferred
because it changes the wire protocol. It is listed in `todo.md`.

### 14.6 RxDB, WatermelonDB, Firestore, Ditto

Source: `src/replication-protocol/index.ts` (RxDB `637e2d742819`) and
`src/sync/index.js` (WatermelonDB `5c463222ecd7`); Firestore and Ditto are
official docs only.

- RxDB starts downstream and upstream loops at `index.ts:128-129`, keeps a
  checkpoint queue at `:119-123`, and takes a conflict handler at `:186`.
- WatermelonDB's pull/push contract carries `lastPulledAt` (`sync/index.js:22`,
  `:58`, `:88-99`) and resolves local conflicts through a resolver at `:99`.
- WatermelonDB's `lastPulledAt` is a server timestamp. Replicord deliberately
  does not use wall-clock ordering, so this mechanism is rejected even though the
  pull/push shape is familiar.
- Firestore's offline model (docs, `firebase.google.com/docs/firestore`) keeps a
  local mutation queue and resumes a listen stream from a token; Ditto's public
  docs describe a proprietary CRDT mesh. Neither source is available in a form
  that can be adopted as a dependency, and both are central/server-managed.
  They are recorded as studied, not as adopted.

### 14.7 SQLite session, Litestream, Kafka

SQLite session (source `ext/session/sqlite3session.c` @ `2da5f5152a4d`):
- `sqlite3session_create` at `:2379`, `sqlite3session_attach` at `:2490`.
- `sqlite3changeset_apply` starts at `:5738`; per-operation application is
  `sessionApplyOneOp` at `:5227-5246`.
- Conflicts are delivered to `xConflict` through the paths at `:4985-5035`, with
  `SQLITE_CHANGESET_DATA` and `SQLITE_CHANGESET_CONFLICT` distinguished at
  `:4954-5001`.
- A missing table aborts at `:5837`.

The session callback is a sound conflict interface, but the session extension
cannot capture inside the business transaction with the same guarantee as the
triggers, and the reported pre-3.54.0 advisory remains. Replicord keeps triggers;
the callback model informs the `Resolution` contract only.

rusqlite 0.43.0 (source @ `43326c07c018`):
- `Connection::prepare_cached` delegates to the per-connection `StatementCache`
  (`src/cache.rs:38`), which is an LRU keyed by trimmed SQL (`src/cache.rs:61`,
  `:139-146`). A `CachedStatement` returns its handle to the cache on drop
  (`src/cache.rs:91-98`). The cache is connection-local and bounded, so the
  prepared-statement count follows the configured capacity, not the schema or
  history size.
- `Connection::execute_batch` prepares and steps each statement in turn
  (`src/lib.rs:559-580`). It does not open a transaction; atomicity must come
  from the caller's `BEGIN IMMEDIATE`.
- `Statement::query_row` expects exactly one row and otherwise errors
  (`src/statement.rs:370-378`); optional lookups need `.optional()`.

Replicord relies on all three properties: the cache is bounded at 128 entries,
metadata migrations run inside an explicit transaction, and absent rows are
handled with `.optional()` rather than error control flow.

Litestream (source `replica.go`, `db.go` @ `4c42955af9a0`):
- `Sync` copies shadow-WAL frames at `replica.go:148-150`.
- `calcPos` at `:301-347` recomputes the resume position by comparing local and
  remote state; an invalid position is marked at `:350-353`.
- Frames are sent transaction by transaction at `:216-246`; retention deletes
  old snapshots and WAL segments at `:391-418`.
- `DefaultMaxSyncWALBytes` is 64 MiB and progressive checkpointing is described
  at `db.go:39-52`.

Replicord borrows the rule “only advance the resume point after the receiver is
durable”, which it already implements through acks. It rejects logical database
copying and WAL shadowing because both require the SQLite file layout and break
the schema-agnostic core.

Kafka (docs, `kafka.apache.org/43/implementation/log`):
- A fetch below the retained log start is an out-of-range condition; the client
  may reset or fail according to `auto.offset.reset`.
- Retention deletes whole segments. A reset to `latest` can therefore skip
  records silently unless the application chooses failure.

Replicord chooses the Kafka “fail loudly” branch: `HistoryPruned` names the
needed and retained counters, and the caller must seed the peer. It never
silently resets a cursor.

### 14.8 Automerge, Loro, Yjs, CR-SQLite, Riak, AntidoteDB

Automerge (source `rust/automerge/src/sync.rs`, `sync/state.rs`, `sync/bloom.rs`
@ `f1fdff85c952`):
- The sync trait is at `sync.rs:113`; `generate_unsigned_sync_message` at `:217`.
- `have`/`need` and the “withhold our have until the peer has our needs” logic
  are at `:240-249`; hash selection at `:262-270`; the unchanged-heads shortcut
  at `:292`; the bloom filter at `:344`; receiving at `:416`; trimming sent
  hashes at `:460`; storing `their_have` at `:489`.
- `State` holds `shared_heads`, `their_need`, `their_have`, `sent_hashes`, and
  `have_responded` at `sync/state.rs:33-59`; `their_have` feeds the bloom query
  at `:203-204`.

Replicord's exact version vector is smaller than a bloom summary for its bounded
origin count and avoids probabilistic false positives. A bloom/have summary is
deferred until origin counts make the 4096-entry summary a measured problem.

Loro (source `crates/loro-internal/src/oplog/pending_changes.rs`,
`crates/loro-internal/src/version.rs` @ `17b4b406c56e`):
- `PendingChange` records a missing predecessor at `pending_changes.rs:17-34`.
- `PendingChanges` is at `:52`; the comment at `:68` states that an entry stops
  mattering when its deps are in the oplog.
- Import is described as order-independent at `:493-498`; dependency and Lamport
  handling for trimmed snapshots is at `:853-873`.
- Loro's version vector stores `(start, end)` spans per peer at `version.rs:33`
  and exposes range operations at `:75-136`.

Replicord's contiguous per-origin counter is a wider-spaced but simpler version
of the same idea. The pending-by-dependency rule is already implemented. Span
encoding would only reduce summary size and is deferred.

Yjs (source `y-protocols/src/sync.js` @ `73b2ff75486c`;
`yjs/src/utils/encoding.js` @ `15b0a622be25`):
- Message types are `syncStep1`, `syncStep2`, and `update` at `sync.js:38-40`;
  step 1 writes the state vector at `:49-50`, step 2 the diff at `:60`, and
  `readSyncMessage` dispatches at `:118`.
- `encodeStateAsUpdateV2` takes a target state vector at `encoding.js:400`;
  `encodeStateVector` is at `:593-610`.

The state-vector-first exchange is the same idea as Replicord's summary, but Yjs
updates are idempotent CRDT structs rather than SQL row operations. No change.

CR-SQLite (source `core/rs/core/src/changes_vtab.rs` @ `43ab94cac537`):
- `crsql_changes_best_index` at `:51`, `crsql_changes_filter` at `:245`,
  `crsql_changes_next` at `:315`, and `db_version` handling at `:366`.
- `sync_bit_honored.rs:6-25` toggles the sync bit and verifies that writes are
  not captured.

The connection-scoped suppression Replicord uses is the same boundary; §10 has
the detailed comparison.

Riak (source `src/vclock.erl` @ `25d9a6fa917e`):
- `descends/2` at `:78-88`; `descends_dot/2` at `:101-103`; `merge/1` at
  `:132-139`.
- `prune/3` at `:240-245` removes entries by a per-entry timestamp threshold.

Dynamo §4.4 describes the same truncation and states plainly that it “can lead
to inefficiencies in reconciliation as the descendant relationships cannot be
derived accurately”. Replicord rejects timestamp-based clock truncation; pruning
is peer-aware and does not rewrite causal metadata.

AntidoteDB (source `apps/antidote_crdt/src/antidote_crdt_set_aw.erl` @
`ed9cfbcaad53`):
- The add-wins set is an `orddict` of member to tokens at `:75`; operations are
  defined at `:80`; downstream update is at `:134-139`.
- The module header at `:40` credits the Riak add-wins set.

This is the strongest argument for keeping set semantics out of v1: they require
a dotted causal context per element. A custom resolver can encode an
append-only set today; a first-class set would be a versioned policy extension.

### 14.9 CockroachDB, Dynamo, Cassini, FoundationDB

CockroachDB (source `pkg/kv/kvserver/rangefeed/processor.go`,
`pkg/kv/kvserver/rangefeed/registry.go` @ `11147ab57483`):
- The processor transforms a range closed timestamp into a rangefeed resolved
  timestamp at `processor.go:129`; `ForwardClosedTS` is at `:225-230`.
- Checkpoint events span the whole range and are always published at
  `registry.go:205-271` and `:398-399`.
- The checkpoint contract means a client may resume after the checkpoint without
  missing the writes below it; compaction that outruns a slow consumer is the
  failure case the design guards against.

Replicord's ack prefix is the same contract for its own log. A per-stream
checkpoint token would let a reconnect avoid re-sending the summary, but it is a
wire change and is deferred.

Dynamo (paper, §4.4): vector clocks detect concurrency, and truncation by
timestamp is explicitly lossy. Replicord uses dotted version vectors without
truncation. Cassini was not retrieved in source or full text for this study, so
no claim is made about its exact technique; it remains an open research item.
FoundationDB source was not retrieved; its documented transaction-log/backup
model is mentioned only as context, not as an adopted mechanism.

### 14.10 Gaps this study identifies

1. **No resumable snapshot transfer.** ElectricSQL chunks by bytes and PowerSync
   invalidates checkpoints; Replicord sends a whole `Snapshot` object. A large
   snapshot must be encoded and transferred by the application. Deferred to wire
   protocol v2.
2. **No checkpoint identity.** A peer progress record is a bare vector. PowerSync
   attaches a write checkpoint and invalidates it when compaction splits data.
   Replicord's summary is exact, so a stale record cannot make a correct peer
   miss operations, but a deliberate reset is only visible as a lower summary.
   Deferred.
3. **No bloom/have summary.** Exact vectors are fine up to the 4096-origin cap;
   Automerge shows the alternative. Deferred behind a measurement.
4. **No per-stream message checkpoint.** CockroachDB and Firestore resume a
   stream from a token; Replicord re-runs the two-phase session. Acceptable for
   the current bounded sessions; deferred.
5. **No first-class observed-remove set.** AntidoteDB and CR-SQLite show the cost;
   custom resolvers cover it. Deferred as a policy extension.

None of these gaps affects the implemented guarantees: atomic capture, durable
acks, bounded pending, typed pruning, and deterministic LWW. They are recorded
so the limitation is explicit rather than implied.

### 14.11 Source index (retrieved 2026-12-08)

All raw files were fetched from `raw.githubusercontent.com` at these commits:

- etcd `93bdce2f78cfa2925ea55d46f1b3de11ec123b24`:
  `server/storage/mvcc/kvstore.go`, `server/storage/mvcc/kvstore_compaction.go`.
- TiKV `5c0a842c3837`:
  `components/raftstore/src/store/peer_storage.rs`.
- CouchDB `3d1cf3c8a923`: `src/chttpd/src/chttpd_db.erl`,
  `src/couch_replicator/src/couch_replicator_scheduler_job.erl`.
- PouchDB `f1212d0c138d`: `packages/node_modules/pouchdb-replication/src/replicate.js`,
  `packages/node_modules/pouchdb-checkpointer/src/index.js`.
- ElectricSQL `3f9809fb0bd8`: `packages/sync-service/lib/electric/shape_cache.ex`,
  `shape_cache/log_chunker.ex`, `plug/serve_shape_plug.ex`,
  `replication/log_offset.ex`, `postgres/snapshot_query.ex`.
- PowerSync `9b380005acc0`: `packages/service-core/src/sync/sync.ts`,
  `util/checkpointing.ts`, `routes/endpoints/sync-stream.ts`,
  `storage/WriteCheckpointAPI.ts`.
- RxDB `637e2d742819`: `src/replication-protocol/index.ts`.
- WatermelonDB `5c463222ecd7`: `src/sync/index.js`.
- rusqlite `43326c07c018`: `src/cache.rs`, `src/lib.rs`, `src/statement.rs`.
- SQLite `2da5f5152a4d`: `ext/session/sqlite3session.c`.
- Litestream `4c42955af9a0`: `replica.go`, `db.go`.
- Automerge `f1fdff85c952`: `rust/automerge/src/sync.rs`, `sync/state.rs`,
  `sync/bloom.rs`.
- Loro `17b4b406c56e`: `crates/loro-internal/src/oplog/pending_changes.rs`,
  `crates/loro-internal/src/version.rs`.
- Yjs `15b0a622be25`: `src/utils/encoding.js`; y-protocols
  `73b2ff75486c`: `src/sync.js`.
- CR-SQLite `43ab94cac537`: `core/rs/core/src/changes_vtab.rs`,
  `core/rs/integration_check/src/t/sync_bit_honored.rs`.
- Riak `25d9a6fa917e`: `src/vclock.erl`.
- AntidoteDB `ed9cfbcaad53`: `apps/antidote_crdt/src/antidote_crdt_set_aw.erl`.
- CockroachDB `11147ab57483`: `pkg/kv/kvserver/rangefeed/processor.go`,
  `pkg/kv/kvserver/rangefeed/registry.go`.

Documentation-only: Kafka (`kafka.apache.org/43/implementation/log`), Cloud
Firestore offline/listen docs, Ditto public docs, FoundationDB architecture
docs. The Dynamo paper is cited from `allthingsdistributed.com` (SOSP 2007),
§4.4. Cassini was not verified in this pass.
