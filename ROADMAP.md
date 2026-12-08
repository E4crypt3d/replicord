# Roadmap

Status: 2026-12-08. Ordered by risk reduction, not by feature count. A phase is
complete only when its tests and documentation exist.

## Now

1. **Close correctness gaps found by the catalog.**
   - Resolver panic conversion is done; add the regression test to CI.
   - Disk-full, write-lock, and read-only-connection tests are done with
     `PRAGMA max_page_count`, a second connection, and `PRAGMA query_only`.
   - Add a true two-process access test and a read-only mount test.
2. **Crash and power-loss evidence.**
   - Process-kill at controlled points (fork/exec harness) for before-commit,
     after-commit, and mid-session.
   - Document that true power loss is not simulated.
3. **History onboarding.**
   - Fresh-target snapshot import and LWW merge are implemented with row,
     column, and delete provenance (`docs/snapshot.md`).
   - Next: an optional protocol message for transfer, custom-column merge, and
     an explicit policy for deleting rows absent from a snapshot.
   - No database-file copy and no fabricated operations in the log.
4. **Compatibility fixtures.**
   - Freeze wire protocol v1 and metadata v5 fixtures.
   - Add a `replicord-compat` test binary that runs the current peer against a
     recorded peer transcript.
5. **Fuzzing and soak.**
   - `cargo-fuzz` target for `Message::decode` is in `fuzz/`; add a target for the
     sync state machine with a mock store.
   - A 60-second soak exists; extend to eight hours with pruning.

## Next

6. **Compact causal metadata.**
   - Replace one dependency row per origin with an encoded version vector per
     operation, if measurements show the row count dominates.
   - Requires a metadata migration and a wire-format version decision.
7. **Snapshot + incremental catch-up benchmarks.**
   - 100k-operation catch-up, 5-peer mesh, file-backed durability.
8. **Transport interop.**
   - A reproducible Cloudflare Worker deployment test.
   - WireGuard and `cloudflared` scripts in `examples/`.
9. **Observability.**
   - Optional tracing hooks behind a feature flag (no runtime dependency in the
     core).
   - Metrics for apply latency, batch sizes, pending depth, prune duration.
10. **Platforms and releases.**
    - Linux x86_64 CI runner, then macOS/Windows compile checks.
    - `cargo semver-checks`, published fixtures, crates.io release once the
      blockers in `PRODUCTION_READINESS.md` close.

## Explicitly deferred

- QUIC/Iroh/libp2p transport: changes dependency and runtime shape; not until
  the replication core is frozen.
- First-class counter/text/list CRDTs: a second data model would break the
  schema-agnostic SQL design. Custom resolvers and append-only rows cover the
  current use cases.
- Byzantine fault tolerance: peers are authenticated and trusted.
- At-rest encryption: requires a vetted SQLCipher-style integration, not
  hand-written crypto.
