# Release evidence

Status: **0.1.0 released 2026-12-08**. This document records what the release
gate proves, what it does not cover, and what a later 1.0 claim would require.
It is evidence, not a second list of limitations; the behavioral boundaries are
in [`docs/limitations.md`](docs/limitations.md).

## 0.1.0 release gate

| Area | Evidence | Result |
|---|---|---|
| Business write + log atomicity | Same-transaction triggers; rollback tests | Pass |
| Crash after commit before ack | Fault-stream and file-backed tests | Pass |
| Process kill | SIGKILL before and after commit; reopen and verify | Pass |
| Cold-start storage recovery | On-disk journal rollback, committed WAL replay, truncated/missing WAL | Pass |
| Idempotent apply | Duplicate, replay, and reordered delivery tests | Pass |
| Deterministic LWW | Per-column order-independence and insert/update merge tests | Pass |
| Report-only conflicts | Persisted records, before-image checks, provenance refusal | Pass |
| Peer authentication | Mutual TLS pinning and protocol identity binding | Pass (`tls`) |
| Transport independence | In-memory, TCP, Unix, TLS, WebSocket, WSS over loopback | Pass |
| Memory bounds | Frame, export, pending, peers, values, conflicts | Pass |
| Snapshot onboarding | Digest, limits, tombstones, LWW stamps, chained snapshots, rollback | Pass |
| Snapshot merge | LWW columns, tombstones, provenance refusal, report-only keep-local | Pass |
| Schema migration | v1 → v2 → v3 → v4 → v5 fixture | Pass |
| Wire format | Frozen handshake, operation, ack, done, and abort bytes | Pass |
| MSRV | `cargo +1.89.0 test --workspace --all-features` | Pass |
| System SQLite | `cargo test --workspace --no-default-features` (3.46.1) | Pass |
| Miri | `cargo miri test -p replicord-core --lib` (19 tests) | Pass |
| Fuzzing | 60 s, 1.53M decoder inputs, no crash | Pass |
| Soak | 300 s, 273,105 rounds, 48,064 sessions, 18.5 MiB RSS | Pass |
| Dependency policy | `cargo deny check advisories bans licenses sources` | Pass |
| Worker relay | `node --check`, 4.3 KB byte relay | Pass |

Commands and dates are recorded in `TEST_COVERAGE_REPORT.md` and
`DEVELOPMENT_LOG.md`. Benchmarks state their hardware and workload in
`BENCHMARK_RESULTS.md`; they are one-machine measurements, not universal
throughput claims.

## Not covered by the 0.1.0 gate

These are known evidence gaps. They do not change the tested contracts above,
but they must not be inferred from a passing suite:

- Physical power loss and storage-firmware failure (process kill and WAL
  recovery are tested).
- A genuinely full filesystem and a read-only mount (simulated with
  `PRAGMA max_page_count` and `query_only`).
- A live Cloudflare Worker, WireGuard, SSH, or `cloudflared` deployment.
- Windows and macOS on this machine (CI jobs exist; local runs were Linux).
- An hours-long soak, adversarial scheduling, and tens of thousands of peers.
- An independent third-party security audit.
- Compatibility with a *released* predecessor (0.1.0 is the first release; the
  v1/v5 fixture becomes the baseline for 0.1.x compatibility tests).
- Android, iOS, and WASM targets.

## What 1.0 additionally requires

1. **Compatibility evidence.** Test the frozen 0.1.0 transcript against every
   later peer and database version; keep the current-plus-previous negotiation
   rule in CI.
2. **Resumable snapshot transfer.** Chunked frames, receiver-side temporary
   storage, checkpoint invalidation, and a typed retry after interruption.
3. **Operational evidence.** Multi-hour soak, disk-full and read-only mounts,
   Windows/macOS runners, and a reproducible Worker deployment test.
4. **Security review.** Independent review of the parser, TLS identity
   binding, snapshot import, and resource bounds.
5. **Observability.** Optional tracing and metrics behind a feature, without
   making the core depend on an async runtime.

## Recommended 0.1.0 use

Replicord 0.1.0 fits an embedded, single-process application that owns its
SQLite connection, assigns globally unique primary keys, uses report-only or
LWW conflict handling deliberately, and keeps independent backups. It is not a
system of record, a hosted sync service, or a substitute for a database
backup.
