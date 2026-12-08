# Development log

Newest first. Each entry records what changed, why, tests, bugs, and remaining
risks. No entry claims work that has no evidence.

## 2026-12-08 — production-hardening directive

### Changed

- Added `RUST_ENGINEERING_STANDARDS.md`, `PERFORMANCE_PLAN.md`,
  `MEMORY_AND_ALLOCATION_REPORT.md`, `UNSAFE_CODE_AUDIT.md`,
  `DISTRIBUTED_SYSTEMS_DESIGN.md`, `THREAT_MODEL.md`,
  `FAILURE_RECOVERY_MATRIX.md`, `COMPATIBILITY_MATRIX.md`,
  `BENCHMARK_RESULTS.md`, `TEST_COVERAGE_REPORT.md`, `EDGE_CASE_CATALOG.md`,
  `ROADMAP.md`, and this log.
- Added `#![forbid(unsafe_code)]` to all five library crates. The only unsafe in
  the workspace is the development allocation profiler, with a written safety
  argument.
- Custom conflict resolvers are now called through `catch_unwind`; a panic
  becomes `Error::ResolverPanicked` and the apply transaction rolls back.
  Regression test: `a_panicking_resolver_aborts_cleanly_without_changing_data`.
- Added `examples/alloc_profile.rs`, a counting-global-allocator harness.
- Recorded the actual allocation counts and a loaded-run benchmark outlier
  rather than smoothing them.
- Rejected non-BINARY primary-key collations at registration (identity safety).
- `cargo +nightly miri test -p replicord-core --lib`: 19 tests passed.
- CI MSRV job now runs the full workspace with all features.
- Added an expired-certificate handshake test and crate repository metadata.
- `ops_after` reports `HistoryPruned` for a peer below the retained prefix.
- `Replica::rekey` refuses an identity that already authored history, with a
  regression test.
- Added `Replica::rekey` and a manual seed test: copy, rekey, write, and sync.
- Added an end-to-end session test for a peer behind the pruned prefix.
- Implemented snapshot onboarding for fresh replicas, with per-row and
  per-column provenance, delete tombstones, transactional import, digest checks,
  baseline-aware LWW winners, and 38 tests. Metadata v5.
- Implemented safe LWW snapshot merge, honoring per-column policies and
  refusing targets with pending operations, pruning boundaries, baselines, or
  overlapping rows without provenance.
- Added cold-start journal/WAL crash tests, a byte-preserving TCP relay test,
  and a two-process TCP synchronization test.
- Fixed chained snapshots dropping tombstones, FK ordering during import,
  capture during import, rekey collisions with snapshot provenance, and merge
  over report-only/custom columns.
- Metadata v4: a per-origin pruning boundary makes `HistoryPruned` exact even
  when winner operations survive below the deleted prefix.
- Added a regression test that a reused operation id with different content is
  ignored.
- Added SIGKILL crash tests (uncommitted rollback, committed survival) and a
  two-process write-lock test.
- Lamport capture saturates instead of overflowing; a maximal remote Lamport
  no longer blocks local writes (reproduced first, then fixed).
- Design only: `docs/snapshot.md`, with safety conditions, rejected
  alternatives, and the tests an implementation must pass.
- Verified `cargo deny check advisories bans licenses sources`; CI now runs
  advisories, docs with warnings denied, system SQLite, Miri, and macOS/Windows
  test jobs.
- Added SQLite failure injection (page limit, write lock, `query_only`), frozen
  wire fixtures, a `cargo-fuzz` target, a 60-second three-peer soak, and a
  file-backed durability benchmark.

### Tests

- `cargo test --workspace --all-features`: pass.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`: clean.
- `cargo fmt --check`: clean.
- `cargo doc --workspace --no-deps --all-features`: clean.
- `cargo +1.89.0 test --workspace --all-features`: pass.
- `cargo run --release -p replicord --example alloc_profile`: capture 15.0
  allocations/op, export 9.2, apply 17.0.
- `cargo +nightly fuzz run message -- -max_total_time=60`: 1,528,923 executions,
  no crash.
- `cargo run --release -p replicord --example soak -- 300`: 273,105 rounds,
  48,064 sessions, 6,000 rows, 18.5 MiB RSS, exact convergence.
- Three quiet `perf` runs: captured 15.8k–16.6k rows/s, export 606k–643k
  ops/s, apply 15.9k–18.7k ops/s, LWW 11.4k–11.5k ops/s.
- `cargo run --release -p replicord --example perf_file`: 16,439 rows/s bulk,
  0.16 ms/commit per row, reopen clean.

### Bugs found and fixed

- Resolver panic previously unwound through apply; now typed and rolled back.
- Earlier in the same session: stale parked duplicate aborting a batch; duplicate
  extreme Lamport moving the clock; missing trigger reinstallation; trailing
  frame bytes accepted after the envelope; `unregister_table` leaving parked
  rows; zero frame budget accepted until late.

### Remaining risks

- No power-loss, disk-full, or multi-process injection.
- No snapshot onboarding after pruning.
- No old-peer/new-peer fixture.
- Miri cannot run the SQLite FFI path.

## 2026-12-08 — transports, bounds, and end-to-end reliability

### Changed

- TCP, Unix-socket, and stdio carriers with timeouts; WebSocket client/server;
  WebSocket inside mutual TLS; public-CA TLS (`tls-public`).
- Cloudflare Worker relay example.
- Export and pending byte budgets; cached SQL; borrowed parameters; larger
  prepared-statement cache.
- Stored Lamport counter in metadata v3 with v1→v2→v3 migration.
- Paged conflicts and bounded remembered peers.

### Bugs found and fixed

- Lamport derived from the applied count could tie with an observed remote
  write; a later local write could lose.
- A duplicate operation with an extreme Lamport advanced the clock.
- A parked operation arriving again in the same batch aborted the batch.
- Capture triggers could be dropped without detection.
- `unregister_table` left parked rows that later aborted apply.
- WebSocket fragmented binary frames were misreported as an unsupported opcode.

## 2026-12-07 — baseline

- Completed phases 1–6 of the original plan: capture, log, sync, conflict
  policies, TLS, pruning/recovery, examples, CI, docs.
- MSRV 1.89 full-suite verification.
- 100+ tests; baseline performance and query plans.
