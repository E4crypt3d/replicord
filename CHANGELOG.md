# Changelog

All notable changes are recorded here. The format follows Keep a Changelog and
the crate follows semantic versioning once 1.0 is reached.

## 0.1.0 — unreleased

First implementation of the replication engine.

### Added

- Transactional capture: per-table triggers write operation rows in the same
  SQLite transaction as the business change, with a connection-scoped echo
  guard.
- Operation log with `(origin peer, counter)` identity, contiguous applied
  prefixes, normalized dependency vectors, and a bounded pending buffer.
- Deterministic apply: idempotent dedupe, dependency-gated ordering, typed
  validation, and `BEGIN IMMEDIATE` transactions.
- Two-phase sync state machine over a transport-neutral `MessageStream`, with
  bounded batches, durable acknowledgements, abort frames, and stall detection.
- Conflict handling: report-only by default, opt-in per-column last-writer-wins
  with `(lamport, origin, counter)` ordering, and named custom resolvers.
- Persisted merge policy, included in the replicated-schema fingerprint.
- Optional TCP + mutual TLS transport with pinned self-signed Ed25519
  certificates, ALPN `replicord/1`, and transport identity bound to the
  protocol handshake.
- Metadata versioning with a v1 -> v2 migration; open-time clock/log
  consistency check; peer-aware history pruning; metadata reset for recovery.
- In-memory transport, fault injection, property tests for shuffled delivery
  and LWW order independence, and hostile-frame fuzzing.
- Documentation: architecture, protocol, conflicts, security, transports,
  recovery, limitations, measured performance.
