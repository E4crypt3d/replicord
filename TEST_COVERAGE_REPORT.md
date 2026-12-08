# Test coverage report

Status: 2026-12-08. This is behavioral coverage, not line coverage. No line
coverage tool (`cargo-llvm-cov`, tarpaulin) was available in this environment.

## Summary

- 257 `#[test]` functions across the workspace test binaries and unit-test modules.
- 2 property tests with randomized seeds and delivery orders.
- 3 proptest fuzz properties over arbitrary frame bytes and envelopes.
- End-to-end tests over in-memory channels, loopback TCP, Unix sockets, mutual
  TLS, WebSocket, and WebSocket inside mutual TLS.
- Randomized four-peer mesh with restarts.
- Fault injection: failed send between commit and ack, stalled peer, bounded
  session, regressed ack, panicking resolver, page-limit exhaustion, write-lock
  timeout, and a read-only connection.

Latest gate:

```sh
cargo test --workspace --all-features            # pass
cargo clippy --workspace --all-targets --all-features -- -D warnings  # clean
cargo fmt --check                                 # clean
cargo doc --workspace --no-deps --all-features    # clean
cargo +1.89.0 test --workspace --all-features     # pass
cargo test --workspace --no-default-features      # pass (system SQLite 3.46.1)
cargo deny check advisories bans licenses sources # pass
```

## Where the tests are

| Area | Files | What is exercised |
|---|---|---|
| Wire format and validation | `replicord-core/src/{protocol,op,vv,value,id}.rs`, `tests/fuzz_frames.rs` | Envelope, magic, versions, trailing bytes, bounds, hostile bytes, counts, value ranges |
| Sync state machine | `replicord-core/src/sync.rs`, `tests/protocol_errors.rs` | Handshake, abort, identity, stall, batch bound, zero budget, progress cap |
| Capture | `tests/phase2.rs`, `tests/edge_cases.rs`, `tests/capture_edges.rs` | Insert/update/delete, multi-row, PK moves, no-op writes, REPLACE, invalid UTF-8, quoted identifiers, trigger reinstatement |
| Apply and idempotency | `tests/phase2.rs`, `tests/edge_cases.rs`, `tests/convergence.rs` | Duplicates, holes, batching, rollback, conflicts, forged identity, unknown table |
| Conflict policies | `tests/convergence.rs`, `tests/e2e.rs`, `tests/property.rs`, `tests/defects.rs` | Report-only, LWW, custom resolvers, order independence, panicking resolver, provenance refusal, insert/update merge, before-image checks |
| Durability and recovery | `tests/maintenance.rs`, `tests/edge_cases.rs` | Crash after commit before ack, clock/log regression, reset, pruning, restart |
| Bounds | `tests/bounds.rs` | Frame/export/pending/peer/conflict limits, large values, batch limit |
| Process death and cold start | `tests/crash.rs` | SIGKILL, rollback journal recovery, committed WAL replay, truncated and missing WAL consistency |
| Process-level TCP | `tests/process_net.rs` | Two processes, two files, real listener, synchronization and exit |
| Tunnel relay | `tests/relay.rs` | Byte-preserving TCP relay between two replicas |
| Worker syntax | `node --check` | Cloudflare Worker example parses |
| Snapshots | `tests/snapshot.rs` | Export/import/merge, digest, limits, LWW provenance, tombstones, chained snapshots, foreign keys, rollback, reopen, reset |
| SQLite failure injection | `tests/sqlite_failures.rs` | Page-limit exhaustion rollback and recovery, write-lock timeout, `query_only` writes |
| Wire compatibility | `tests/wire_fixture.rs` | Frozen bytes for handshake, operations, acknowledgement, done, abort |
| TLS negative paths | `tests/tls.rs` | Untrusted certificates, wrong server name, expired certificate |
| End-to-end | `tests/e2e.rs`, `tests/two_people.rs`, `tests/stress.rs`, `tests/net.rs`, `tests/websocket.rs`, `tests/tls*.rs` | Three peers, two people offline/restart, four-peer mesh, real sockets, TLS, WebSocket |
| API contract | `tests/api_contract.rs` | `Send`/`Sync`, error composition, `Debug`/`Clone` |

## Property and fuzz tests

| Test | Property |
|---|---|
| `shuffled_delivery_converges_for_disjoint_writers` | Any delivery order of disjoint writes converges |
| `lww_is_order_independent` | Two random apply orders produce the same LWW state |
| `arbitrary_bytes_never_panic` | Arbitrary 0–4 KiB input never panics; also run under Miri for the core lib |
| `arbitrary_payloads_behind_a_valid_envelope_never_panic` | Arbitrary payload after a valid header never panics |
| `frame_limit_is_respected` | Oversized declared lengths are rejected |

The proptest corpus is not persisted; failures print a seed. A failing seed must
become a named regression test. No such failure is currently open.

## Explicitly not covered

- True power loss (process kill is tested), a genuinely full filesystem, a read-only mount, corrupt WAL,
  and filesystem-level backup/copy. Disk exhaustion is simulated with
  `PRAGMA max_page_count`, and read-only with `PRAGMA query_only`.
- Independent applications writing to one database as different replicas. Two
  processes of the same replica and lock contention are tested; a read-only
  mount is not.
- A live Cloudflare Worker, WireGuard, SSH, or `cloudflared` tunnel.
- Windows and macOS on this machine; CI jobs exist but were not run locally.
- Android, iOS, or WASM.
- Old-peer ↔ new-peer compatibility before 0.1.0; the 0.1.0 transcript is the
  baseline for future compatibility tests.
- Line/branch coverage percentages.
- Long-running soak (hours/days), continuous sync under memory pressure, and
  tens of thousands of peers.
- Untrusted custom resolvers beyond the panic case; nondeterminism cannot be
  detected automatically.
- SQLite features that are documented as unsupported.

## Test quality rules

- A bug fix keeps the failing scenario as a regression test.
- A test that cannot fail is removed or rewritten.
- Timing-sensitive tests use bounded timeouts and fail; they do not sleep-hang.
- Randomized tests use fixed seeds or print the seed on failure.
- Network tests bind ephemeral loopback ports and set read/write timeouts.
- Tests do not hide errors with `let _ =` unless the error is the subject.

## Fuzzing

`fuzz/` contains a `cargo-fuzz` target for `Message::decode`. A 60-second run
executed 1,528,923 inputs without a crash (2026-12-08). The corpus is not
committed. The store and transport handshakes have no fuzz target yet.

## Soak

`examples/soak.rs` runs three file-backed replicas with random writes, sessions,
and restarts, then asserts exact convergence. A 300-second run completed 273,105
rounds and 48,064 sessions at 18.5 MiB RSS with exact convergence. This is
not an hours-long soak.
