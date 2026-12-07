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

## 8. Identified risks and unresolved questions

**Risks**
- Trigger-based capture can add meaningful write overhead; must be measured, not assumed.
- `AFTER UPDATE` triggers do not naturally express "which column changed" without column-specific triggers or preupdate hooks; metadata size can grow.
- GC safety with peers offline for months is fundamentally a policy decision: defaults must be conservative and explicit.
- Custom conflict resolvers must be deterministic or they break convergence; needs documented constraints and tests.
- Restored-from-backup databases can have replayed/rolled-back counters; detection and controlled resync needed.
- Protocol/serialization compatibility is easy to break accidentally; needs CI guardrails (`cargo semver-checks`, versioned fixtures).
- Session extension advisory and SQLite bundled-version lag need tracking.

**Unresolved questions for the user (answer before Phase 2 design freeze)**
1. Target platforms (Linux/macOS/Windows/mobile/WASM) and whether WASM is in scope.
2. MSRV policy: 1.89 (core only) vs 1.91 (iroh-compatible) vs latest stable.
3. ~~Crate license~~ — resolved 2026-12-07: **MIT-only** (user decision).
4. Which CRDT column types are actually needed (counter, set, text, fractional index) vs LWW/report-only for v1.
5. Is at-rest encryption of the operation log required, or is TLS-in-transit sufficient?
6. Should the tailoring application's schema be a design input, or must v1 stay schema-agnostic?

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

## 12. Sources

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
- Source study artifacts kept at `/tmp/opencode/replicord-src/`: `cr-sqlite/core/rs/core/src/{triggers.rs,local_writes/after_update.rs,changes_vtab_write.rs}`, `loro-internal-1.20.0/src/oplog/pending_changes.rs`, `automerge-0.12.0/src/sync.rs`, `rusqlite-0.43.0/src/session.rs`, `iroh-1.6.0/src/endpoint.rs` (retrieved 2026-12-07).
