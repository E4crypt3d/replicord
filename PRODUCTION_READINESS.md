# Production readiness

Status: **not production-ready**. This file records what is proven, what is not,
and what blocks a 1.0 claim. Passing tests is necessary, not sufficient.

## Gate

| Area | Evidence | Status |
|---|---|---|
| Business write + log atomicity | Same-transaction triggers; rollback tests | Proven |
| Crash after commit before ack | Fault-stream + file-backed test | Proven |
| Process kill (SIGKILL) | Uncommitted rollback and committed survival tests | Proven |
| Cold-start storage recovery | On-disk journal rollback, committed WAL replay, truncated/missing WAL consistency | Proven for simulated cold starts |
| True power loss | No hardware rig | Not proven |
| Idempotent apply | Duplicate and replay tests | Proven |
| Deterministic LWW | Order-independence tests | Proven |
| Report-only conflict visibility | Persisted records + tests | Proven |
| Peer authentication | Mutual TLS pinning + identity binding | Proven for `tls` |
| Transport independence | In-memory, TCP, Unix, TLS, WebSocket, WSS | Proven on loopback |
| Memory bounds | Frame, export, pending, peers, values, conflicts | Proven by tests |
| File-backed performance | 16.4k rows/s bulk; 0.16 ms/commit per row | Partial (one machine) |
| Schema migration | v1→v2→v3→v4→v5 fixture | Proven |
| Snapshot onboarding (fresh target) | Digest, limits, tombstones, LWW stamps, chained snapshots, rollback | Proven |
| Snapshot merge into local rows | LWW columns, tombstones, provenance refusal, report-only keep-local | Proven |
| MSRV | 1.89 all features | Proven |
| System SQLite | 3.46.1 full test suite | Proven |
| Miri (core only) | Nightly 1.102, 19 lib tests | Proven for the pure-Rust core |
| Disk full | `max_page_count` simulation, rollback and recovery test | Partial (not a real full filesystem) |
| Read-only connection | `query_only`, typed failure and recovery | Partial (not a read-only mount) |
| Multi-process use | Two processes synchronizing over TCP; lock contention on one file | Proven for separate replicas and lock contention |
| Tunnel transparency | Byte-preserving TCP relay synchronization | Proven locally |
| Old peer ↔ new peer | No released version/fixture | Not proven |
| Fuzzing | 60 s, 1.53M decoder inputs, no crash | Partial |
| Long soak | 300 s, 273,105 rounds, 48,064 sessions, 18.5 MiB RSS | Partial (not hours) |
| Live Cloudflare Worker / WireGuard | No deployment | Not proven |
| Windows/macOS | No local runner; CI jobs added | Not proven here |
| Android/WASM | No target or runner | Not supported |
| Security review | Internal only | Partial |
| Dependency advisories | `cargo deny check advisories bans licenses sources` | Proven as of the last run |

## Known correctness limitations

1. Non-binary primary-key collations are rejected; `BINARY` is required.
2. Report-only does not converge conflicting writes; it records them.
3. A new peer cannot reconstruct history that was pruned. A snapshot/bootstrap
   format is required.
4. A forgotten peer blocks pruning until its progress row is removed.
5. A malicious authenticated peer can send a new operation with an extreme
   Lamport value and exhaust the local clock.
6. Cloned identities/counters are not detected.
7. `INSERT OR REPLACE` needs `recursive_triggers` to capture the implicit delete.
8. Locally generated `INTEGER PRIMARY KEY` values collide across replicas.
9. A custom resolver must be deterministic; this cannot be enforced.
10. No at-rest encryption.

## Blockers to a 1.0 release

These are ordered by data-safety risk:

1. **True power-loss evidence.** Process kill, on-disk journal rollback,
   committed WAL replay, and truncated/missing WAL consistency are tested.
   Physical power loss and storage firmware behavior are not.
2. **Disk-full and lock behavior.** Add `PRAGMA max_page_count` and second
   connection tests.
3. **Snapshot transfer and tombstone coverage.** Snapshot import and LWW merge
   are implemented and tested. Protocol-level transfer, deleting local rows
   absent from a snapshot, and custom-column merge are not.
4. **Compatibility fixture.** Freeze protocol v1/metadata v5 and test an old
   transcript against the current build.
5. **Fuzz and soak.** A dedicated `cargo-fuzz` target and an hours-long soak.
6. **CI matrix.** MSRV all-features, x86_64, macOS/Windows compile checks, Miri
   for the core, `cargo-audit`/advisories.
7. **Independent security review.**

## What can be trusted today

- A single-process, Linux/macOS server or desktop application with SQLite, one
  connection per replica, UUID/ULID keys, and mutual TLS between peers.
- Report-only or LWW merge, with conflicts surfaced to the application.
- Databases that fit comfortably in memory/disk and are pruned deliberately.
- Not a system of record without independent backups.
