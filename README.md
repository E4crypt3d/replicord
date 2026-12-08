# Replicord

Embeddable, peer-to-peer replication for SQLite databases. Independent replicas
capture their own writes, exchange only what a peer is missing, and apply
operations idempotently without a central service.

**0.1.0** is the first public release. It is a small, synchronous Rust library
for applications that own their SQLite connection and want deterministic,
schema-preserving replication over any byte stream.

## At a glance

| | |
|---|---|
| **Model** | Per-row operation log with exact version vectors and per-origin counters |
| **Schema** | Ordinary SQLite tables with a `NOT NULL` primary key; no rewrite to CRDT tables |
| **Conflict policy** | Report-only by default; opt-in deterministic LWW or a custom resolver |
| **Capture** | In the business transaction through SQLite triggers |
| **Durability** | Business row and log rows commit or roll back together |
| **Transports** | Any blocking `Read + Write`: TCP, Unix socket, stdio, mutual TLS, WebSocket/`wss`, byte relays |
| **Onboarding** | Logical snapshot import or LWW merge; no database-file copy during sync |
| **MSRV** | Rust 1.89 (1.91 when the optional Iroh transport is enabled) |
| **License** | MIT |

## Install

```toml
[dependencies]
replicord = { git = "https://github.com/alexander-alex-roy/replicord", tag = "v0.1.0" }
```

The default `bundled` feature compiles SQLite from source. To link a system
SQLite instead, disable default features; it must be 3.45.3 or newer (3.54.0 or
newer if the session `changeset_apply` path is enabled).

```toml
replicord = { git = "https://github.com/alexander-alex-roy/replicord", tag = "v0.1.0", default-features = false }
```

For a local checkout, use a path dependency to `crates/replicord`.

## Quick start

```rust
use replicord::{PeerId, Replica, ReplicaConfig};

let mut replica = Replica::open("/path/app.db", ReplicaConfig::new(PeerId::random()?))?;
replica.connection().execute_batch(
    "CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL)",
)?;
replica.register_table("notes")?;

replica.connection().execute("INSERT INTO notes(body) VALUES (?1)", ["hello"])?;
```

Synchronization runs over any `MessageStream` implementation, so a TCP socket,
a WebSocket relay, a Cloudflare Worker byte relay, or an in-memory pipe all work
without touching the replication engine.

```rust
use replicord::{Role, SyncConfig};

let config = SyncConfig::default();
replicord::synchronize(&mut replica, &mut stream, Role::Initiator, &config)?;
```

Two complete examples are in `crates/replicord/examples/`: `two_peers` for an
in-memory session and `tcp_two_peers` for a real listener.

## Guarantees

- A business write and its replication-log rows commit in one SQLite
  transaction, or neither does.
- Operation identity is `(origin peer, per-origin counter)`, with no gaps in
  the applied log, so a version vector is an exact statement of what a replica
  holds.
- Applying is idempotent; duplicates are ignored after validation.
- An operation whose dependencies have not arrived is stored in a bounded
  pending buffer, never applied out of order.
- A peer acknowledgement is recorded only after the receiver's transaction
  commits; a crash between commit and acknowledgement re-sends, never skips.
- Remote data never overwrites or deletes local data silently. Unresolvable
  concurrent writes are persisted with their reason and surfaced through
  `Replica::conflicts()`.
- Opt-in per-table/per-column policies (deterministic last-writer-wins, custom
  resolvers) converge regardless of delivery order; the default remains
  report-only.
- Peers negotiate protocol version and replicated-schema fingerprint, and
  reject mismatches with typed errors before touching data.
- Every received frame is size-limited and validated before a transaction
  starts; hostile input produces typed errors, not panics.

## Boundaries

- Replicord is not a server and provides no peer discovery, NAT traversal, or
  relay service. Connect peers through TCP, TLS, a tunnel, or a relay you
  operate.
- The default report-only policy records concurrent writes as conflicts; it
  does not merge them. Choose LWW or a resolver per table or column.
- Rows created on several replicas need globally unique primary keys. Locally
  generated `INTEGER PRIMARY KEY` values collide.
- No at-rest encryption. TLS protects data in transit only.
- Snapshots are trusted input and are transferred by the application; they are
  not signed.
- No first-class counter, set, text, list, or fractional-index CRDT types.

The complete, itemized list with the required application behavior is in
[Limitations](docs/limitations.md).

## Release

- Changelog: [CHANGELOG.md](CHANGELOG.md)
- Publish procedure and verification gate: [RELEASING.md](RELEASING.md)
- Compatibility: wire protocol v1, metadata schema v5
- Supported platforms: Linux, macOS, and Windows where a supported Rust
  toolchain and SQLite build are available. WASM and mobile targets are not
  tested in 0.1.0.

## Documentation

- [Architecture](docs/architecture.md) and
  [architecture decisions](ARCHITECTURE_DECISIONS.md)
- [Protocol](docs/protocol.md), [conflicts](docs/conflicts.md),
  [recovery](docs/recovery.md), and [snapshots](docs/snapshot.md)
- [Security](docs/security.md), [threat model](THREAT_MODEL.md), and
  [security audit](SECURITY_AUDIT.md)
- [Transports](docs/transports.md), including the
  [Cloudflare Worker example](crates/replicord/examples/cloudflare-worker/worker.js)
- [Performance](docs/performance.md),
  [benchmark results](BENCHMARK_RESULTS.md), and
  [performance plan](PERFORMANCE_PLAN.md)
- [Compatibility matrix](COMPATIBILITY_MATRIX.md),
  [failure recovery matrix](FAILURE_RECOVERY_MATRIX.md), and
  [edge case catalog](EDGE_CASE_CATALOG.md)
- [Test coverage](TEST_COVERAGE_REPORT.md) and
  [release evidence](PRODUCTION_READINESS.md)
- [Roadmap](ROADMAP.md), [development log](DEVELOPMENT_LOG.md),
  [research](research.md), [plan](plan.md), and [checklist](todo.md)

## Development

```sh
cargo test --workspace --all-features
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo doc --workspace --no-deps --all-features
```

The workspace contains five crates: `replicord` (facade), `replicord-core`
(protocol and sync state machine), `replicord-sqlite` (capture and apply),
`replicord-transport` (TCP, TLS, WebSocket), and `replicord-testing` (test
harness).
