# Replicord — todo

Executable checklist. Governed by `AGENTS.md`; rationale in `research.md`; phase gates in `plan.md`.
Mark an item `[x]` only with evidence (test output, command, or file present). Never mark a stub complete.

**Status 2026-12-08:** 0.1.0 is released and tagged. Phases 1–7 are complete
except the explicitly deferred protocol work below; those items are future
versions, not stubs in the release. `cargo test --workspace --all-features`
runs 257 integration/unit tests plus doctests; `cargo clippy --workspace
--all-targets --all-features -- -D warnings`, `cargo fmt --check`, and
`cargo doc --no-deps` with warnings denied are clean. Metadata schema is v5;
snapshots support fresh import and LWW merge.

## Phase 1 — Research and architecture

- [x] Verify Rust stable and local toolchain (1.99.1 observed; MSRV 1.89 verified).
- [x] Verify SQLite release history (3.55.0 observed 2026-12-07) and bundled version in `libsqlite3-sys 0.40.0` (3.54.1).
- [x] Verify crate versions, licenses, MSRVs via crates.io API (rusqlite, loro, automerge, iroh, libp2p, quinn, rustls, tokio, postcard, serde, zstd, proptest, criterion, crypto crates).
- [x] Study CR-SQLite README, constraints, clock/changes model; record borrow/reject decisions.
- [x] Study SQLite session extension docs and limitations; record advisory caveat.
- [x] Study Loro sync (version vectors, pending ops) and Automerge sync (Have/bloom, versioned messages).
- [x] Study Iroh and libp2p transport models; decide feature-gated transport abstraction.
- [x] Evaluate Ditto, libSQL/Turso, ElectricSQL, walship, loomabase/crdt-sync; reject with reasons.
- [x] Produce `research.md` comparison table, dependency table, build-vs-adopt recommendation, risks, open questions.
- [x] Produce `plan.md` with invariants, layout, data model, wire protocol, phase gates, version matrix, decision log.
- [x] Produce `AGENTS.md` with research/reproduce workflow, code-quality and version-support rules.
- [x] Produce `todo.md` with checkboxes.
- [x] Revision pass: deep source study of CR-SQLite table/column CRDTs and networking caveats, Loro VV/frontiers/pending ops and "when not to rely on CRDTs", Automerge sync protocol, Iroh/libp2p transport boundaries.
- [x] Verify rustls 0.23.48 source maps `SignatureScheme::ED25519` to webpki and supports mandatory pinned client certificates; verify `rcgen 0.14.12` availability and license.
- [x] Confirm decisions: MSRV 1.89 core/sqlite with iroh 1.91-gated; MIT-only license; desktop, server and mobile targets anywhere Rust and SQLite run.
- [x] Resolve echo amplification gap: SQLite trigger schema rules rule out TEMP guard tables; use connection-scoped UDF guard; document connection requirement.
- [x] Source-level study: CR-SQLite triggers/merge/causal length, Loro pending-change queue, Automerge sync deadlock/reset logic, rusqlite session scoping, Iroh ALPN compatibility; record file:line evidence in `research.md` §10.
- [x] Map the user's tailoring app as one example consumer only; core crate stays schema-agnostic and central-service-free (`research.md` §11).
- [x] Final review: no app-specific tables, fields or business rules in crate sources; search on 2026-12-07 found none. Reliability for arbitrary schemas remains the release bar.
- [x] User decisions recorded in `research.md` §8: platforms, MIT license, schema-agnostic core; CRDT scope and at-rest encryption decided from mature-library evidence (`research.md` §12).
- [x] Survey mature CRDT libraries from primary docs and source: CR-SQLite, Loro, Automerge, Yjs; record types and boundaries in `research.md` §12 with URLs and observation date.
- [x] Robustness and flexibility criteria: deterministic convergence, typed conflicts, bounded memory, crash-safe apply, versioned opt-in extension through the policy registry (`plan.md` §10).
- [x] Documentation standard added to `AGENTS.md`; public rustdoc, guides, evidence, migration notes, changelog and synchronous doc updates are required for every change.
- [ ] Review and approve the as-built architecture in `plan.md` (phase gates are already implemented).

## Phase 2 — Minimal working replication

- [x] Create workspace `Cargo.toml` and the five crates.
- [x] Set `rust-version` (MSRV 1.89), MIT-only `LICENSE`, README.
- [x] Typed error enum and `Result` aliases; peer input never panics.
- [x] Metadata schema with explicit version and forward migration.
- [x] Connection-scoped `replicord_capture_enabled()` / encode functions.
- [x] Trigger installation for INSERT/UPDATE/DELETE, guarded by capture.
- [x] Apply-path echo suppression by flipping the connection-local flag.
- [x] Tests: remote apply emits no local op; PK change is delete+insert; `col = col` is silent.
- [x] Counter allocation `(peer_id, counter)`, persisted in the transaction.
- [x] `register_table` with PK/schema validation and unsupported-shape detection.
- [x] Incremental export ("changes since version X") with bulk dependency loading.
- [x] In-memory test transport.
- [x] Validation, dedupe, idempotent apply, pending buffer, contiguous prefixes.
- [x] Sync loop: hello -> summary -> batch -> durable apply -> ack, plus abort frames.
- [x] Rollback leaves no log rows.
- [x] Tests: two peers, three peers (relay), reconnection/catch-up, duplicate delivery, out-of-order buffering, large bounded batches.
- [x] Test: crash between apply commit and ACK does not advance the sender cursor.
- [x] `cargo test`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` all green.

## Phase 2 hardening

- [x] Bounded pending buffer and origin count; typed resource-limit errors.
- [x] Frame and batch byte budgets; no over-limit encoding.
- [x] `BEGIN IMMEDIATE` apply transactions; nested-transaction rejection.
- [x] Forged-identity, unknown-table, and PK-update rejections tested.
- [x] Crash-after-commit-before-ACK recovery test.
- [x] Pending buffer survives restart; metadata newer-version rejection; identity pinning; schema drift on open.
- [x] Storage classes (NULL/INTEGER/REAL/TEXT/BLOB), WITHOUT ROWID, composite PK, generated columns, multi-row statements tested.
- [x] Quoted/Unicode identifiers, PK moves, no-op writes, boundary values, invalid UTF-8 rollback, table unregistration, and trigger reinstatement tested.
- [x] Hostile-frame fuzzing with proptest (no panics).
- [x] Capture ~16.8k rows/s, export ~633k ops/s, apply ~16.4k ops/s; method and hardware recorded in `docs/performance.md`.
- [x] `INSERT OR REPLACE` support behind `recursive_triggers`, with a test.
- [x] Limitations and architecture documented.

## Phase 3 — Conflict resolution

- [x] Deterministic LWW with `(lamport, peer_id, counter)` tie-break, opt-in per table/column.
- [x] Lamport stored in `_replicord_state`, advanced by capture and apply; a local write after an observed remote write has a greater Lamport value (tested). No clock-based causality.
- [x] Per-column independent resolution (concurrent updates to different columns both survive).
- [x] Custom resolver trait with deterministic contract and named registry.
- [x] Presence LWW for insert/delete; delete beats concurrent update; reinsert after delete works.
- [x] ReportOnly remains the default; conflicts persisted with reasons.
- [x] Policy is part of the schema fingerprint; mismatched peers refuse to sync.
- [x] Metadata v1 -> v2 -> v3 -> v4 -> v5 migration tested from a real old-schema fixture, including Lamport and pruning-boundary tables.
- [x] Property tests: shuffled LWW delivery is order-independent; report-only convergence for disjoint writers.
- [x] Tests: same-column tie, different columns, concurrent inserts, delete vs update, reinsert, custom resolver, policy mismatch.
- [x] fmt/clippy/tests green.

## Phase 4 — Networking and security

- [x] `MessageStream` trait: framed send/receive, bounded frames, optional proven identity.
- [x] Self-signed Ed25519 certificates with `rcgen`; certificate hash as peer identity.
- [x] TCP + rustls mutual TLS with pinned certificates, ALPN `replicord/1`, handshake and I/O timeouts.
- [x] Peer allowlist: certificates outside the pinned set are rejected during the handshake.
- [x] Public-CA TLS client (`tls-public`) with system roots and an explicit-root variant, tested against a local rustls server.
- [x] Protocol identity must equal the transport-proven identity.
- [x] Framed, versioned envelope: magic, wire version, message type, size limit.
- [x] All peer bytes validated before any transaction; typed errors.
- [x] Schema fingerprint and protocol negotiation with typed incompatibility errors.
- [x] Tests: unauthorized client, untrusted server, identity mismatch, malformed/oversized/truncated frames, future protocol/envelope versions, self-connection.
- [x] Hostile-frame proptest fuzzing.
- [x] Generic `FramedStream` over any blocking `Read + Write`, with a bounded length prefix and flush on write.
- [x] TCP, Unix-domain socket, and stdio carriers with connect/read/write timeouts and explicit frame limits.
- [x] WebSocket client and server (RFC 6455 handshake vector tested), subprotocol `replicord/1`, optional bearer authorization, ping/pong, close, masking, and message-size bounds.
- [x] WebSocket over mutual TLS (`wss`) with transport identity forwarded to the protocol handshake.
- [x] Cloudflare Worker relay example (`examples/cloudflare-worker/`) and transport guide covering WireGuard, SSH, `cloudflared`, and `socat`.
- [x] End-to-end tests: two file databases over loopback TCP, Unix sockets, WebSocket, mutual TLS, and WebSocket inside mutual TLS.
- [ ] Optional QUIC (`quinn`) / Iroh / libp2p transports. Planned, not yet implemented; `docs/transports.md` records the current boundary and the feature-gated runtime requirements.

## Phase 5 — Production hardening

- [x] Crash injection between apply commit and ACK; recovery verified.
- [x] `BEGIN IMMEDIATE` apply transactions and nested-transaction rejection.
- [x] Database restored from backup: clock/log regression detected on open.
- [x] `reset_replication_metadata()` recovery path, tested end to end.
- [x] Peer-aware GC: prunes only below the minimum acknowledged prefix, keeps newest ops and LWW winners.
- [x] Test: history pruning keeps winners, preserves user data, and later syncs still work.
- [x] Peer progress recorded from acknowledgements only (regression fixed and tested).
- [x] Corrupted metadata (truncated log, clock ahead) yields typed errors, never silent repair.
- [x] Metadata v1 -> v5 migration from a real old-schema fixture, including the stored Lamport column, pruning-boundary table, and snapshot baseline tables.
- [x] Bounded pending (count and bytes), origins, remembered peers, dependencies, values, rows, frames, and batches.
- [x] Paged conflict reads so a large conflict table is not loaded in one call.
- [x] Export stops at the frame byte budget, so large values cross in several batches instead of materializing one oversized in-memory batch.
- [x] Per-table SQL built once, prepared-statement reuse, and borrowed query parameters on the write and apply paths.
- [x] Two-people offline-edit/restart e2e and randomized four-peer mesh stress test with restarts.
- [x] System SQLite (`--no-default-features`) runs the full test suite on 3.46.1; runtime guard requires SQLite >= 3.45.0.
- [x] Measured harness with hardware, command, ranges, and medians in `docs/performance.md` and `BENCHMARK_RESULTS.md`.
- [x] `cargo deny` configuration and license CI job.
- [ ] Old-peer <-> new-peer synchronization fixture against a published previous protocol. No released previous build exists; an older protocol version is rejected cleanly and frozen wire fixtures cover the current format.
- [x] Rust 1.89.0 (declared MSRV) passes `cargo +1.89.0 test --workspace --all-features`. System-SQLite `--no-default-features` runs the full suite on 3.46.1 (>= 3.45 guard). The local stable is 1.99.1; other stable releases were not installed.
- [ ] Physical power-loss testing (process kill, cold-start journal rollback, committed WAL replay, and truncated/missing WAL consistency are tested; storage firmware is not).
- [x] Snapshot onboarding design with safety conditions and required tests (`docs/snapshot.md`).
- [x] Snapshot export/import for fresh targets, with per-row, per-column, and delete tombstones; digest, limits, target-emptiness, schema, primary-key, and baseline validation.
- [x] Snapshot LWW merge into a target with local rows; report-only/custom columns keep local values; refuses pending, pruning boundaries, baselines, and provenance-less overlaps.
- [x] Snapshot metadata v5 baseline tables; migration from v1–v4; reset clears baseline state.
- [x] Reject non-binary primary-key collations, reserved/temporary tables, and case-variant duplicate registrations.
- [x] `rekey` refuses identities already used by operations, clock, or snapshot provenance.
- [x] Cold-start crash tests: on-disk rollback journal, committed WAL replay, uncommitted WAL rollback, truncated/missing WAL consistency.
- [x] Byte-preserving TCP relay test for Worker/WireGuard/socat-shaped tunnels.
- [x] Two-process TCP synchronization between independent file replicas.
- [x] `node --check` for the Cloudflare Worker example and a CI job for it.
- [x] Public user-journey tests for quick start, offline conflict review, custom resolvers, unregister/recreate, invalid calls, and identity mismatch.
- [x] Snapshot merge and per-column policy tests.
- [x] 300-second three-peer file-backed soak with exact convergence (273k rounds, 18.5 MiB RSS).
- [x] Process-kill (SIGKILL) tests before and after commit; two-process write-lock test.
- [x] Disk-full (page limit), read-only connection, and expired-certificate tests.
- [x] 60-second `cargo-fuzz` run on `Message::decode` (1.53M inputs, no crash).
- [x] Wire fixtures freeze handshake, operation, ack, done, and abort bytes.
- [x] Unresolved/non-binary primary-key collation rejection.
- [x] In-process custom resolver panics become typed errors and roll back.
- [x] `cargo deny check advisories bans licenses sources` passes locally.
- [x] Miri on `replicord-core --lib` (19 tests).

## Phase 6 — Public release

- [x] README with status, guarantees, quick start, and limits.
- [x] `docs/architecture.md`, `protocol.md`, `conflicts.md`, `security.md`, `transports.md`, `recovery.md`, `limitations.md`, `performance.md`.
- [x] Runnable examples: two peers, offline reconnection, custom conflict resolution, TCP, WebSocket, query plans, performance, file-backed durability, soak, and snapshot onboarding.
- [x] CI: fmt, clippy (all features), tests (default, all features, system SQLite), MSRV, docs with warnings denied, licenses/bans/sources/advisories, Miri for the core, fuzzing, Worker syntax, and macOS/Windows test jobs.
- [x] CHANGELOG with scope and upgrade notes.
- [x] `cargo doc --no-deps` clean; `missing_docs` warning enabled and satisfied across the workspace.
- [x] Version 0.1.0, release notes, changelog date, and annotated `v0.1.0` tag.
- [x] Package and verify `replicord-core`; dry-run upload accepted by crates.io.
- [x] Release runbook with the five-crate publish order (`RELEASING.md`).
- [ ] Publish the five crates in dependency order. Requires `CARGO_REGISTRY_TOKEN`; the release workflow is `.github/workflows/release.yml`.

## Phase 7 — Cross-language study and defect sweep

- [x] Source-level study of etcd, TiKV, CouchDB/PouchDB, ElectricSQL, PowerSync, RxDB, WatermelonDB, SQLite session, Litestream, Kafka (docs), Automerge, Loro, Yjs, CR-SQLite, Riak, AntidoteDB, CockroachDB, Dynamo; evidence in `research.md` §14.
- [x] Record adopt/defer/reject decisions in `plan.md` §12.
- [x] Reproducer + fix: an LWW insert no longer discards a newer column update (`a_winning_insert_does_not_discard_a_newer_column_update`).
- [x] Reproducer + fix: LWW update/delete/custom resolver refuse a row with no logged provenance (`lww_does_not_overwrite_a_row_without_captured_provenance`, `lww_does_not_delete_a_row_without_captured_provenance`, `a_custom_resolver_does_not_run_on_a_row_without_provenance`).
- [x] Reproducer + fix: an operation logged as a conflict is excluded from winner queries, so a second refused update or delete cannot overwrite an untracked row (`a_rejected_update_does_not_become_provenance`, `a_rejected_delete_does_not_become_provenance`).
- [x] Reproducer + fix: report-only update and delete refuse a row with no provenance; report-only delete also requires the local row to match its before image (`report_only_update_does_not_overwrite_a_row_without_provenance`, `report_only_delete_does_not_remove_a_row_without_provenance`).
- [x] Reproducer + fix: `rekey` refuses an identity recorded as a peer, pending origin, or pruning boundary (`rekey_refuses_an_identity_this_replica_already_knows_as_a_peer`).
- [x] Reproducer + fix: a mismatched identity is rejected before metadata migration; the refused database is not modified (`opening_with_the_wrong_identity_does_not_migrate_the_database`).
- [x] Reproducer + fix: mixed-origin export fills the batch limit instead of taking only the per-origin share (`export_fills_the_batch_when_one_origin_is_short`).
- [x] Cloudflare Worker relay: `binaryType = "arraybuffer"`, non-ArrayBuffer rejection, origin-connect failure handling; docs updated to the 32 MiB message limit and free-plan limits (observed 2026-12-08).
- [ ] Resumable, chunked snapshot transfer over the wire (prerequisite: wire protocol v2). Deferred from `research.md` §14.10.
- [ ] Checkpoint identity/checksum and explicit invalidation (prerequisite: a wire/storage field). Deferred.
- [ ] Bloom/have summary for very large origin sets (prerequisite: a measured regression above the exact-vector bound). Deferred.
- [ ] Per-stream checkpoint token to resume a session without re-exchanging summaries. Deferred.
- [ ] First-class observed-remove set policy (prerequisite: dot-based causal context and a versioned policy id). Deferred.
- [ ] Garbage-collect baseline stamps once a logged winner supersedes them. Storage-only; the count is bounded by the imported snapshot. Deferred.
- [ ] Reverse-connection Worker relay (origin dials out to a Durable Object, clients pair through it) so a private origin needs no public listener. Deferred; needs a pairing protocol, object storage, and authentication design. The current example is a one-way byte relay and requires a public origin.

## Explicitly unsupported, not stubs

- QUIC/Iroh/libp2p, at-rest encryption, and certificate revocation lists.
- Snapshot-over-the-wire protocol transfer, custom-column merge, and deleting local rows absent from a snapshot.
- Resumable snapshot chunks, checkpoint checksums, bloom summaries, per-stream checkpoint tokens, and first-class OR-set policies (see Phase 7 deferrals).
- Multi-process applications sharing one database file as different replicas.
- Physical power loss and storage-firmware fault injection.
- Snapshot signatures or authenticity checks; `decode` verifies integrity, not origin. Treat snapshots as trusted input.
- An independent third-party security audit.
- A Cloudflare Worker origin behind a private address: Workers cannot open TCP to localhost, private network addresses, or Cloudflare IPs; use a public hostname or Tunnel.

## Standing checklist (every task)

- [ ] Research primary sources before deciding; cite URLs and observation date.
- [ ] Write failing test/reproducer and confirm failure before fixing.
- [ ] Implement smallest correct change; handle edge cases explicitly.
- [ ] Run `cargo test`, `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`; record commands and results.
- [ ] Update docs/changelog when behavior or compatibility changes.
- [ ] Report: implemented, files touched, tests run, limitations, risks, next steps.
- [ ] Verify latest and recent toolchain/SQLite/peer-version compatibility where applicable.
- [ ] Never put todo numbers, checklist references, or completion notes in source code; mark progress only in `todo.md`.
- [ ] Keep code and comments human and professional; no AI-slop phrasing, filler, emoji, or obvious restatement.
