# Production readiness

Status: **not production-ready**. This file records what is proven, what is not,
and what blocks a 1.0 claim. Passing tests is necessary, not sufficient.

## Gate

| Area | Evidence | Status |
|---|---|---|
| Business write + log atomicity | Same-transaction triggers; rollback tests | Proven |
| Crash after commit before ack | Fault-stream + file-backed test | Proven |
| Idempotent apply | Duplicate and replay tests | Proven |
| Deterministic LWW | Order-independence tests | Proven |
| Report-only conflict visibility | Persisted records + tests | Proven |
| Peer authentication | Mutual TLS pinning + identity binding | Proven for `tls` |
| Transport independence | In-memory, TCP, Unix, TLS, WebSocket, WSS | Proven on loopback |
| Memory bounds | Frame, export, pending, peers, values, conflicts | Proven by tests |
| File-backed performance | 16.4k rows/s bulk; 0.16 ms/commit per row | Partial (one machine) |
| Schema migration | v1→v2→v3 fixture | Proven |
| MSRV | 1.89 all features | Proven |
| System SQLite | 3.46.1 check | Partial (check, not full tests) |
| Miri (core only) | Nightly 1.102, 19 lib tests | Proven for the pure-Rust core |
| Power loss | No rig | Not proven |
| Disk full | `max_page_count` simulation, rollback and recovery test | Partial (not a real full filesystem) |
| Read-only connection | `query_only`, typed failure and recovery | Partial (not a read-only mount) |
| Multi-process writers | No test | Not proven |
| Old peer ↔ new peer | No released version/fixture | Not proven |
| Fuzzing | 60 s, 1.53M decoder inputs, no crash | Partial |
| Long soak | 60 s, 77,892 rounds, 14,761 sessions, 17 MiB RSS | Partial |
| Live Cloudflare Worker / WireGuard | No deployment | Not proven |
| Windows/macOS/Android/WASM | No runner | Not proven |
| Security review | Internal only | Partial |
| Dependency advisories | `cargo-deny` licenses in CI; advisories not run locally | Partial |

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

1. **Crash/power-loss evidence.** Add a process-kill harness and document what
   SQLite guarantees; do not claim more than tested.
2. **Disk-full and lock behavior.** Add `PRAGMA max_page_count` and second
   connection tests.
3. **Snapshot onboarding.** Without it, pruning and new peers are incompatible.
4. **Compatibility fixture.** Freeze protocol v1/metadata v3 and test an old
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
