# Roadmap

Status: **0.1.0 released 2026-12-08.** Ordered by risk reduction, not feature
count. A milestone is complete only when its tests and documentation exist.

## Released in 0.1.0

- Transactional trigger capture, exact version vectors, dependency-gated apply,
  bounded pending, and durable acknowledgements.
- Report-only conflicts plus deterministic per-column LWW and custom resolvers.
- Metadata v5 migration, peer-aware pruning, and recovery/reset paths.
- Fresh-target snapshot import and safe LWW snapshot merge.
- TCP, mutual TLS, public-CA TLS, WebSocket/WSS, Unix-socket, and stdio
  transports.
- Cloudflare Worker byte relay with current Worker limits documented.
- Source-level design study and cross-language decisions in `research.md` §14
  and `plan.md` §12.

## 0.1.x — maintenance

- Fix data-safety or compatibility defects found in the first release.
- Keep the frozen v1 wire / v5 metadata transcript green.
- Keep the five crates publishable in dependency order.
- Publish patch releases only with a changelog entry and the full release gate.

## 1.0 — compatibility and operations

1. **Compatibility fixtures.** Run the 0.1.0 transcript against every later
   peer and database version; test current-plus-previous negotiation in CI.
2. **Resumable snapshot transfer.** Chunked frames, receiver temporary storage,
   checkpoint identity, and typed resume after interruption.
3. **Operational evidence.** Multi-hour soak with pruning, real disk-full and
   read-only mounts, Windows/macOS runners, and a reproducible Worker
   deployment test.
4. **Independent security review.** Parser, TLS identity binding, snapshot
   import, and resource bounds.
5. **Observability.** Optional tracing and metrics behind a feature, without a
   runtime dependency in the core.
6. **Causal metadata compaction.** Only if measurements show dependency rows
   dominate; requires a metadata migration and a wire-version decision.

## Later

- Optional QUIC/Iroh/libp2p transport, behind a feature and a trait
  implementation; no async runtime in the default build.
- First-class set/counter policies if a dot-based causal context can be added
  without weakening the SQL model.
- At-rest encryption through a vetted integration, never hand-written crypto.

## Explicitly deferred

- Byzantine fault tolerance: peers are authenticated and trusted.
- Server-side query/sync rules: Replicord stays peer-to-peer and schema
  agnostic.
- Wall-clock ordering: Lamport values and per-origin counters remain the only
  ordering inputs.
